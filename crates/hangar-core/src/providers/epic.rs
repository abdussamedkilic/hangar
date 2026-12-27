use super::{LibraryProvider, ProviderError};
use crate::model::{Platform, PlatformEntry};
use std::path::PathBuf;

/// Where installed games are recorded: the old launcher's `.item` manifests, or the
/// new launcher's (v2, 0.137+) `installations.jsonl` in its app data dir.
enum Source {
    Manifests(PathBuf),
    AppData(PathBuf),
}

pub struct EpicProvider {
    source: Source,
}

impl EpicProvider {
    pub fn with_dir(manifests_dir: PathBuf) -> Self {
        Self { source: Source::Manifests(manifests_dir) }
    }

    pub fn with_app_data(dir: PathBuf) -> Self {
        Self { source: Source::AppData(dir) }
    }

    pub fn detect() -> Option<Self> {
        if let Some(d) = v2_app_data_dir().filter(|d| d.join("installations.jsonl").is_file()) {
            return Some(Self::with_app_data(d));
        }
        let p = PathBuf::from(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests");
        p.exists().then(|| Self::with_dir(p))
    }
}

/// The v2 launcher writes its data dir to `HKCU\Software\Epic Games\EpicGamesLauncher\AppDataPath`.
#[cfg(windows)]
fn v2_app_data_dir() -> Option<PathBuf> {
    use winreg::{enums::HKEY_CURRENT_USER, RegKey};
    let key = RegKey::predef(HKEY_CURRENT_USER).open_subkey(r"Software\Epic Games\EpicGamesLauncher").ok();
    key.and_then(|k| k.get_value::<String, _>("AppDataPath").ok())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("com.epicgames.eglv2")))
}

#[cfg(not(windows))]
fn v2_app_data_dir() -> Option<PathBuf> {
    None
}

fn launch_uri(namespace: &str, item_id: &str, app: &str) -> String {
    format!("com.epicgames.launcher://apps/{namespace}%3A{item_id}%3A{app}?action=launch&silent=true")
}

fn is_addon(item: &serde_json::Value) -> bool {
    item.get("categories")
        .and_then(|c| c.as_array())
        .is_some_and(|c| c.iter().any(|x| x.get("path").and_then(|p| p.as_str()) == Some("addons")))
}

/// Reads an install folder from HKLM; `None` if the folder is gone (a stale key).
#[cfg(windows)]
fn registry_dir(path: &str, value: &str) -> Option<String> {
    use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};
    let dir: String = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(path).ok()?.get_value(value).ok()?;
    std::path::Path::new(&dir).is_dir().then_some(dir)
}

#[cfg(not(windows))]
fn registry_dir(_path: &str, _value: &str) -> Option<String> {
    None
}

/// Everything installed according to the v2 launcher: its own installs plus third-party managed ones.
fn installed_v2(
    jsonl: &str,
    catalog_json: Option<&str>,
    lookup: impl Fn(&str, &str) -> Option<String>,
) -> Vec<PlatformEntry> {
    let mut out = parse_installations(jsonl, catalog_json);
    for e in catalog_json.map(|c| parse_third_party(c, lookup)).unwrap_or_default() {
        if !out.iter().any(|x| x.platform_id == e.platform_id) {
            out.push(e);
        }
    }
    out
}

/// Games bought on Epic but installed by another launcher (the EA app) never get a record in
/// `installations.jsonl`. Their catalog entry names the registry value holding the install folder;
/// `lookup(key path, value name)` reads it.
fn parse_third_party(catalog_json: &str, lookup: impl Fn(&str, &str) -> Option<String>) -> Vec<PlatformEntry> {
    let Ok(catalog) = serde_json::from_str::<serde_json::Value>(catalog_json) else { return vec![] };
    let Some(items) = catalog.get("items").and_then(|i| i.as_object()) else { return vec![] };
    items
        .iter()
        .filter_map(|(item_id, v)| {
            let item = v.get("item")?;
            let text = |v: &serde_json::Value| v.as_str().filter(|x| !x.is_empty()).map(str::to_string);
            let attr = |k: &str| text(item.get("customAttributes")?.get(k)?.get("value")?);
            attr("ThirdPartyManagedApp")?;
            if is_addon(item) {
                return None;
            }
            let app = item.get("releaseInfo")?.as_array()?.iter().find_map(|r| text(r.get("appId")?))?;
            // Some catalog entries double the separators.
            let key = attr("RegistryPath")?.replace(r"\\", r"\");
            let dir = lookup(&key, &attr("RegistryKey")?)?;
            Some(PlatformEntry {
                platform: Platform::Epic,
                launch_uri: launch_uri(item.get("namespace")?.as_str()?, item_id, &app),
                platform_id: app,
                title: text(item.get("title")?)?,
                installed: true,
                install_path: Some(dir),
                size_bytes: None,
                last_played: None,
                playtime_min: None,
                install_uri: Some("com.epicgames.launcher://store".to_string()),
                launch_args: vec![],
                cover_url: None,
                edition: None,
                copy: None,
            })
        })
        .collect()
}

/// Parses the v2 launcher's `installations.jsonl` (first line is a header). It is an append-only
/// log: the last record per `installationId` wins, and an uninstall appends a `deleted` record
/// (which has no `complete`). Titles and the add-on check come from its `catalog-cache.json`; without a catalog entry the install
/// folder name stands in for the title.
pub fn parse_installations(jsonl: &str, catalog_json: Option<&str>) -> Vec<PlatformEntry> {
    let catalog: Option<serde_json::Value> = catalog_json.and_then(|c| serde_json::from_str(c).ok());
    let item = |id: &str| catalog.as_ref().and_then(|c| c.get("items")?.get(id)?.get("item"));
    let mut records: Vec<serde_json::Value> = Vec::new();
    for line in jsonl.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v.get("installationId").is_none() {
            continue;
        }
        records.retain(|r| r["installationId"] != v["installationId"]);
        records.push(v);
    }
    let mut out = Vec::new();
    for v in records {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty());
        if v.get("complete").and_then(|x| x.as_bool()) != Some(true) {
            continue;
        }
        let (Some(app), Some(ns), Some(item_id), Some(dir)) = (s("artifactId"), s("namespace"), s("itemId"), s("dir"))
        else {
            continue;
        };
        let cat = item(item_id);
        if cat.is_some_and(is_addon) {
            continue;
        }
        let title = cat
            .and_then(|i| i.get("title")?.as_str())
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| dir.rsplit(['\\', '/']).find(|p| !p.is_empty()).map(str::to_string));
        let Some(title) = title else { continue };
        out.push(PlatformEntry {
            platform: Platform::Epic,
            platform_id: app.to_string(),
            title,
            installed: true,
            install_path: Some(dir.to_string()),
            size_bytes: None,
            last_played: None,
            playtime_min: None,
            launch_uri: launch_uri(ns, item_id, app),
            install_uri: Some("com.epicgames.launcher://store".to_string()),
            launch_args: vec![],
            cover_url: None,
            edition: None,
            copy: None,
        });
    }
    out
}

pub fn parse_item(json: &str) -> Option<PlatformEntry> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty());
    let b = |k: &str| v.get(k).and_then(|x| x.as_bool());
    if b("bIsIncompleteInstall") != Some(false) || b("bIsApplication") != Some(true) {
        return None;
    }
    let is_addon = v
        .get("AppCategories")
        .and_then(|c| c.as_array())
        .is_some_and(|c| c.iter().any(|x| x.as_str() == Some("addons")));
    if is_addon {
        return None;
    }
    let app = s("AppName")?;
    Some(PlatformEntry {
        platform: Platform::Epic,
        platform_id: app.to_string(),
        title: s("DisplayName")?.to_string(),
        installed: true,
        install_path: s("InstallLocation").map(str::to_string),
        size_bytes: v.get("InstallSize").and_then(|x| x.as_u64()),
        last_played: None,
        playtime_min: None,
        launch_uri: launch_uri(s("CatalogNamespace")?, s("CatalogItemId")?, app),
        install_uri: Some("com.epicgames.launcher://store".to_string()),
        launch_args: vec![],
        cover_url: None,
        edition: None,
        copy: None,
    })
}

impl LibraryProvider for EpicProvider {
    fn platform(&self) -> Platform {
        Platform::Epic
    }

    fn is_available(&self) -> bool {
        match &self.source {
            Source::Manifests(d) => d.exists(),
            Source::AppData(d) => d.join("installations.jsonl").is_file(),
        }
    }

    fn scan(&self) -> Result<Vec<PlatformEntry>, ProviderError> {
        let manifests_dir = match &self.source {
            Source::Manifests(d) => d,
            Source::AppData(d) => {
                let Ok(src) = std::fs::read_to_string(d.join("installations.jsonl")) else { return Ok(vec![]) };
                let catalog = std::fs::read_to_string(d.join("cache").join("prod").join("catalog-cache.json")).ok();
                return Ok(installed_v2(&src, catalog.as_deref(), registry_dir));
            }
        };
        let Ok(dir) = std::fs::read_dir(manifests_dir) else { return Ok(vec![]) };
        let mut out = Vec::new();
        for f in dir.flatten() {
            if f.path().extension().and_then(|e| e.to_str()) != Some("item") {
                continue;
            }
            let Ok(src) = std::fs::read_to_string(f.path()) else { continue };
            if let Some(e) = parse_item(&src) {
                out.push(e);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fx(name: &str) -> String {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/epic").join(name);
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn item_to_entry() {
        let e = parse_item(&fx("real-deathsdoor.item")).unwrap();
        assert_eq!(e.platform, Platform::Epic);
        assert_eq!(e.platform_id, "65d73e3be8824829b5b788bd849b6559");
        assert_eq!(e.title, "Death's Door");
        assert!(e.installed);
        assert_eq!(e.install_path.as_deref(), Some(r"C:\Program Files\Epic Games\DeathsDoor"));
        assert_eq!(e.size_bytes, Some(3927634783));
        assert_eq!(e.last_played, None);
        assert_eq!(e.playtime_min, None);
        assert_eq!(
            e.launch_uri,
            "com.epicgames.launcher://apps/f588333a02fe4011980472c7be02db12%3A267fb10f28a141ec94a715f1cb24954d%3A65d73e3be8824829b5b788bd849b6559?action=launch&silent=true"
        );
        assert_eq!(e.install_uri.as_deref(), Some("com.epicgames.launcher://store"));
    }

    #[test]
    fn skips_dlc_and_incomplete() {
        assert!(parse_item(&fx("synthetic-dlc.item")).is_none());
        assert!(parse_item(&fx("synthetic-incomplete.item")).is_none());
        assert!(parse_item("not json").is_none());
    }

    #[test]
    fn missing_dir_is_empty() {
        let p = EpicProvider::with_dir(PathBuf::from("/definitely/not/here"));
        assert_eq!(p.scan(), Ok(vec![]));
    }

    #[test]
    fn scan_reads_items() {
        let d = std::env::temp_dir().join(format!("hangar-epic-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("A.item"), fx("real-deathsdoor.item")).unwrap();
        std::fs::write(d.join("B.item"), fx("synthetic-dlc.item")).unwrap();
        std::fs::write(d.join("C.item"), "garbage").unwrap();
        std::fs::write(d.join("ignored.txt"), fx("real-deathsdoor.item")).unwrap();
        let got = EpicProvider::with_dir(d.clone()).scan().unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].title, "Death's Door");
    }

    #[test]
    fn v2_installation_matches_v1_entry() {
        let got = parse_installations(&fx("real-installations.jsonl"), Some(&fx("synthetic-catalog-cache.json")));
        assert_eq!(got.len(), 1);
        let mut v1 = parse_item(&fx("real-deathsdoor.item")).unwrap();
        v1.size_bytes = None; // installations.jsonl carries no size
        assert_eq!(got[0], v1);
    }

    #[test]
    fn v2_skips_incomplete_addons_and_garbage() {
        let got = parse_installations(&fx("synthetic-installations.jsonl"), Some(&fx("synthetic-catalog-cache.json")));
        let ids: Vec<_> = got.iter().map(|e| (e.platform_id.as_str(), e.title.as_str())).collect();
        assert_eq!(ids, vec![("Fig", "Fig Game"), ("Nc", "NoCatalog")]);
        assert_eq!(
            got[0].launch_uri,
            "com.epicgames.launcher://apps/ns1%3Aitem1%3AFig?action=launch&silent=true"
        );
    }

    #[test]
    fn v2_last_record_per_installation_wins() {
        let removed = fx("real-installations-uninstalled.jsonl");
        assert_eq!(parse_installations(&removed, None), vec![]);
        // Reinstalled, then updated: one entry, from the newest record.
        let line = |dir: &str| format!(
            r#"{{"installationId":"6E14640A09BF156C6BC3CD9E7382EFCC","complete":true,"dir":"{dir}","namespace":"n","itemId":"i","artifactId":"a"}}"#
        );
        let again = format!("{}\n{}\n{}\n", removed.trim_end(), line("D:/Old"), line("D:/New"));
        let got = parse_installations(&again, None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].install_path.as_deref(), Some("D:/New"));
    }

    #[test]
    fn v2_without_catalog_uses_folder_name() {
        let got = parse_installations(&fx("real-installations.jsonl"), None);
        assert_eq!(got[0].title, "DeathsDoor");
    }

    #[test]
    fn v2_scan_reads_app_data_dir() {
        let d = std::env::temp_dir().join(format!("hangar-epic-v2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("cache/prod")).unwrap();
        std::fs::write(d.join("installations.jsonl"), fx("real-installations.jsonl")).unwrap();
        std::fs::write(d.join("cache/prod/catalog-cache.json"), fx("synthetic-catalog-cache.json")).unwrap();
        let p = EpicProvider::with_app_data(d.clone());
        assert!(p.is_available());
        let got = p.scan().unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].title, "Death's Door");
    }

    fn fake_registry(path: &str, value: &str) -> Option<String> {
        (path == r"SOFTWARE\WOW6432Node\Studio\EA Game" && value == "Install Dir")
            .then(|| r"C:\Program Files\EA Games\EA Game\".to_string())
    }

    #[test]
    fn ea_managed_game_is_found_through_the_registry() {
        let got = parse_third_party(&fx("synthetic-catalog-ea-managed.json"), fake_registry);
        assert_eq!(got.len(), 1, "{got:?}");
        let e = &got[0];
        assert_eq!((e.platform, e.platform_id.as_str(), e.title.as_str()), (Platform::Epic, "aves", "EA Game"));
        assert!(e.installed);
        assert_eq!(e.install_path.as_deref(), Some(r"C:\Program Files\EA Games\EA Game\"));
        assert_eq!(e.launch_uri, "com.epicgames.launcher://apps/ns1%3Aea1%3Aaves?action=launch&silent=true");
    }

    #[test]
    fn ea_managed_game_already_recorded_is_not_repeated() {
        let line = r#"{"installationId":"X","complete":true,"dir":"D:/Own","namespace":"ns1","itemId":"ea1","artifactId":"aves"}"#;
        let got = installed_v2(line, Some(&fx("synthetic-catalog-ea-managed.json")), fake_registry);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].install_path.as_deref(), Some("D:/Own"));
    }

    #[test]
    fn ea_managed_without_catalog_is_empty() {
        assert_eq!(installed_v2("", None, fake_registry), vec![]);
        assert_eq!(parse_third_party("not json", fake_registry), vec![]);
    }

    /// Prints what the real launcher data on this PC yields:
    /// `cargo test -p hangar-core live_epic_scan -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_epic_scan() {
        for e in EpicProvider::detect().expect("no Epic launcher data").scan().unwrap() {
            println!("{} | {} | {:?} | {}", e.platform_id, e.title, e.install_path, e.launch_uri);
        }
    }
}

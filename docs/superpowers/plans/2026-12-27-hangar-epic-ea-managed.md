# Epic games installed through the EA app

Status: implemented 2026-12-27 on `fix/epic-ea-managed`, released as 0.1.2.

## Problem

STAR WARS Jedi: Survivor was bought on Epic but installed by the EA app into
`C:\Program Files\EA Games\Jedi Survivor\`. Hangar shows it as not installed ("Kur").

## Root cause (checked on this PC)

- `EpicProvider` learns about installed games only from `installations.jsonl`. Epic writes no record
  there for games the EA app installs, so only the account's owned entry (`epic:aves`,
  `installed: false`) reaches the DB.
- Epic's `cache/prod/catalog-cache.json` says where to look. For this item
  (`items["2fe49c652c354df88a00c12fbf7aef28"].item`):
  - `namespace` = `5a2ea5980ac147c195775039195a3081`
  - `customAttributes.ThirdPartyManagedApp.value` = `Origin`
  - `customAttributes.RegistryPath.value` = `SOFTWARE\WOW6432Node\Respawn\Jedi Survivor`
  - `customAttributes.RegistryKey.value` = `Install Dir`
  - `releaseInfo[0].appId` = `aves` (equals Hangar's Epic `platform_id`)
- Reading that value under HKLM gives the real install folder, and the folder exists.
- Only one other catalog item is EA-managed (Battlefront II, `MtMassive`); it has no registry value, so it
  correctly stays uninstalled.

## Approach

Keep it an Epic entry; no EA provider. In the v2 scan, also walk the catalog for EA-managed items and
emit an installed entry when the registry folder exists. `library.rs` already merges it with the
owned entry by `platform_id`, so card, cover and collections stay as they are. No UI or DB change.

Out of scope: games owned directly in the EA app; the two Ubisoft items that have a `RegistryPath` but no
`ThirdPartyManagedApp` (that registry key does not tell an Epic copy from a Ubisoft one).

## Steps

1. **Failing tests** in `crates/hangar-core/src/providers/epic.rs`, with a small new fixture holding only
   the fields above:
   - folder found: one installed entry, `platform_id` `aves`, title, `install_path`, Epic launch URI
   - no registry value: no entry
   - no `ThirdPartyManagedApp`: no entry, even with a `RegistryPath`
   - add-on, or missing `appId`: no entry
   - already in `installations.jsonl`: not listed twice
2. **Parser**: `parse_third_party(catalog_json, lookup: impl Fn(&str, &str) -> Option<String>)`.
   The lookup is injected so it is tested without a registry. Collapse `\\` to `\` in `RegistryPath`
   (another catalog item has it doubled).
3. **Registry lookup**: HKLM through `winreg`, `None` off Windows, and only if the folder exists
   (an uninstall may leave the key behind).
4. **Wire into `scan`** for `Source::AppData`, skipping ids already found.
5. **Verify**: `cargo test -p hangar-core`, `cargo clippy`, then the live dry run on a DB copy.
6. **User check** in the Tauri window: rescan, card shows "Oyna", click it.
7. Squash-merge, build and install the update.

## Launch check

Does the current URI (`com.epicgames.launcher://apps/<ns>%3A<item>%3Aaves?action=launch&silent=true`) start an
EA-managed game in the v2 launcher? Yes: the user pressed "Oyna" and the game started through Epic and the EA
app, so no separate `link2ea://` launch URI is needed.

<p align="center"><img src="ui/logo.png" width="96" alt="Autrex Mini"></p>

<h1 align="center">Autrex Mini</h1>

<p align="center">
  Pick a League of Legends skin, press Apply, play. Open source, small and fast.<br>
  <a href="https://github.com/Spryzenweb/autrex-mini/releases/latest"><b>Download for Windows and macOS</b></a> ·
  <a href="https://autrex.app/mods">Custom skins</a> ·
  <a href="https://discord.com/invite/9pRAkEmu5e">Discord</a>
</p>

<p align="center"><img src="docs/screenshot.png" alt="Autrex Mini" width="900"></p>

---

Autrex Mini is the skin changer from [Autrex](https://autrex.app), cut down to one
job. It does not use LTK (cslol): skins are written straight into the game's own
WAD files with **WadAlign**, in a way that keeps every archive's header and table
of contents byte-for-byte the game's, and the game's files come back when the
match ends.

## Features

- Every champion and skin, chromas included (skins the library does not have are greyed out)
- **Everyone else on default skins**: one switch, and every other player in your match (teammates
  and enemies) shows their base skin on your screen, while the skins you picked stay
- Your own custom mods: `.fantome` and `.zip` skins, maps, fonts and HUD mods, each with an on/off switch
- One click to put the game files back
- A clear "applied" card after each Apply: what went in, what was left out, what to do next
- Skin packages downloaded once and cached, checked against the library's hashes
- Repeat builds in a second or two (placement plans are cached per game version)
- Settings: window size (Compact to Extra large), Classic or Winter theme with falling snow,
  and how much disk space downloads, mods, caches and backups take (with one-click clearing)
- Windows: an installer or a single portable `.exe`. macOS: a `.dmg` for Apple silicon and Intel

## Screenshots

| Applied | Settings |
| --- | --- |
| <img src="docs/applied.png" alt="Skins applied" width="440"> | <img src="docs/settings.png" alt="Settings" width="440"> |

## How to use

1. Install and open Autrex Mini. It finds League of Legends by itself; if it doesn't, press **Game folder**.
2. Pick a champion on the left, then a skin (and a chroma if you like).
3. Optional: under **Custom mods**, press **+ Add** for your own mods. More at [autrex.app/mods](https://autrex.app/mods).
   Turn on **Everyone else on default skins** to see every other champion in its base skin.
4. Press **Apply** before your match starts.
5. **Keep Autrex Mini open** until the match ends: it restores the game's files when the game closes.
   If the app was closed early, opening it again restores them.

Windows and macOS. The macOS build is published as a `.dmg` on the releases page;
this repository builds the Windows app.

### macOS: first launch

The Mac app isn't notarized, so macOS blocks it or says it is damaged. After you drag
**Autrex Mini** into Applications, open **Terminal** and run this once:

```bash
xattr -cr "/Applications/Autrex Mini.app"
```

Then open Autrex Mini as usual.

## Building

Needs [Rust](https://rustup.rs) and Node.js (only for the Tauri CLI).

```bash
npx @tauri-apps/cli@2 build
```

The installer lands in `src-tauri/target/release/bundle/nsis/`. Pushing a `v*` tag
builds it on GitHub Actions and attaches it to a release.

## Layout

| Path | What it is |
| --- | --- |
| `ui/` | The whole interface: plain HTML, CSS and JavaScript, no build step |
| `src-tauri/src/lib.rs` | Commands the UI calls: state, apply, restore, custom mods, settings, window |
| `src-tauri/src/skins.rs` | Downloads skins from LeagueSkins, checked against its manifest |
| `src-tauri/src/custom_mods.rs` | The user's own mods |
| `src-tauri/src/wadalign/` | The injector: WAD patching, BIN/GameData edits, placement plans, restore |

## Credits

- Skins come from [LeagueSkins](https://github.com/Alban1911/LeagueSkins); champion data from [CommunityDragon](https://communitydragon.org).

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

## Disclaimer

Custom skins change only what you see on your own screen. Using third-party tools with
League of Legends is at your own risk. Autrex Mini is not endorsed by or affiliated with
Riot Games. League of Legends is a trademark of Riot Games, Inc.

## License

[MIT](LICENSE)

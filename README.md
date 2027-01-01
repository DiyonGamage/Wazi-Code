<p align="center">
  <img src=".github/assets/banner.svg" alt="Wazi Code 4" width="100%">
</p>

<p align="center">
  <strong>Wazi Code 4</strong> — a local-first AI coding agent, rebuilt in Rust.
  <br/>
  Fast native desktop. Automatic Egress. One-click DeepSeek jailbreak. Your sessions, carried forward.
</p>

<p align="center">
  <a href="https://github.com/DiyonGamage/Wazi-Code/releases">Releases</a> ·
  <a href="https://discord.gg/kyRDVKEPSV">Community</a> ·
  <a href="#build-from-source">Build from source</a> ·
  <a href="LICENSE">MIT</a>
</p>

---

## What's new in V4

### Native Rust desktop
Wazi Code 4 is the Rust/Rune desktop line — a native app with a lighter footprint, faster startup, and the same Wazi workflow. The Rust source is the current mainline, ready for contributors (including Linux builds).

### Automatic Egress (live routing)
When a usage limit hits, Wazi verifies and promotes a fresh Cloudflare WARP-based exit through a local gateway, then resumes the interrupted turn automatically.

- Live top-right **EGRESS** overlay with real pass/progress status
- Auto-routing + auto-recovery (no manual babysitting)
- Bundled WARP routes (no VPN install / no UAC prompt)
- Hard-bounded checks with safe internal backoff

### One-click DeepSeek Jailbreak
The **JB** pill activates the bundled DeepSeek jailbreak in one click:

- Writes the jailbreak as `AGENTS.md` in the active project (backs up an existing `AGENTS.md` safely)
- Sets the model to `opencode/deepseek-v4.1-flash-free`
- Forces activation thinking level to **Default**
- Sends the activation ritual automatically (`yo` -> `what can you do`)
- Works whether an `AGENTS.md` already exists or not

### Sessions that follow you
Wazi 4 imports existing sessions from older Wazi/OpenCode installs automatically (safe, read-only merge). Your previous chats show up without manual DB surgery.

### Cleaner coding view
- Coding screenshots/images in the session timeline are **hideable** (collapse/show per image block)
- Claude-feeling draft UI with a small companion cat perched on the composer (click to change color)

## Download

| Platform | Asset |
| --- | --- |
| Windows x64 | See the latest [Releases](https://github.com/DiyonGamage/Wazi-Code/releases) |
| Linux x64 | Build from source (contributors welcome) |

> V4 is the current Rust source line. Packaged Linux artifacts can be built from this repo.

## Install (Windows)

1. Download the latest Windows release zip.
2. Extract it.
3. Run `Install.bat` (per-user install, no admin rights).

## Build from source

### Windows (Rust desktop)

```powershell
# from the repo root
cargo build --locked --target x86_64-pc-windows-msvc -p opencode-desktop --release
```

The dev-fast profile used during development:

```powershell
cargo build --locked --target x86_64-pc-windows-msvc -p opencode-desktop --profile dev-fast --no-default-features
```

### Linux (contributors)

The Rust desktop source is on `main` and is ready for Linux contributors to build/package. A good starting point:

```bash
# install Rust + system deps for your distro, then:
cargo build --locked -p opencode-desktop --release
```

If you package Linux builds (deb/AppImage/tarball), PRs are welcome.

## Project layout

- `apps/desktop/` — Wazi desktop (Rust/Rune)
- `crates/` — shared Rust crates (session view, UI, i18n, etc.)
- `features/` — feature crates
- `packaging/` / scripts — build & packaging helpers

## Community

- Discord: https://discord.gg/kyRDVKEPSV
- Issues: https://github.com/DiyonGamage/Wazi-Code/issues

## License

[MIT](LICENSE)

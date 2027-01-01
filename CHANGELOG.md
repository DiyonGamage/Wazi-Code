# Changelog

All notable changes to Wazi Code are recorded here. The format is based on [Keep a Changelog](https://keepachangelog.com/), and versions follow the GitHub [releases](https://github.com/DiyonGamage/Wazi-Code/releases).

## [4.0.0] — 2026-12-30

The Rust/Rune desktop line. Wazi Code 4 replaces the Electron shell with a native Rust + Rune desktop app while keeping the OpenCode engine, tools, plugins and provider support.

### Added

- **Native Rust + Rune desktop** (`apps/desktop`) — native GPU UI with no Electron runtime; sessions, code view, terminal and browser pane run in one native app.
- **Automatic Egress** — a stable loopback gateway (`crates/wazi-egress`) fronts provider traffic. When a free-usage limit hits, Wazi verifies and promotes a fresh Cloudflare WARP-based exit (built-in MASQUE or WireGuard identities, or an installed WARP client), swaps the gateway upstream without restarting the engine, and resumes the interrupted turn automatically. A live **EGRESS** overlay shows real pass/progress state.
- **One-click DeepSeek jailbreak** — the **JB** pill activates the single built-in DeepSeek jailbreak: sets `opencode/deepseek-v4.1-flash-free` with **Default** thinking, writes the prompt to `AGENTS.md` in the active project (backing up any existing file to `AGENTS.md.wazi-backup`), and automatically sends the activation messages `yo` → `what can you do`. Turning it off restores the original `AGENTS.md`. Embedded in the binary — no runtime downloads — and strictly off by default.
- **Session import** — sessions from older Wazi / OpenCode installs are imported automatically with a safe, read-only merge, so existing chats appear without manual database work.
- **Cleaner coding view** — coding images in the session timeline are hideable per block; the composer ships a draft UI with a companion cat (click to change color).
- **Linux packages** — `AppImage`, `.deb`, `.rpm` and portable `.tar.zst` for Linux x64, plus an Arch `PKGBUILD` in `packaging/arch/`.
- **Health ledger** for Egress routes: quota-limited, IP-blocked and failing candidates are remembered with cooldowns so rotation does not burn exits.

### Changed

- README, banner, social preview, architecture diagram and repo docs rewritten for Wazi Code 4.
- Upstream OpenCode (Rune) reference docs moved to `docs/upstream/`; v3.0.0 Linux CLI patch archived under `docs/archive/v3.0.0/`.
- Windows build script and launcher aligned to version `4.0.0`; version identity is read from `apps/desktop/src/wazi_version.rs`.
- Arch package updated to `4.0.0`.
- Linux workflow trigger cleaned up (dropped stale `wip/0.9.0` branch).

### Fixed

- Compact provider error messages.
- Tightened the egress gateway.
- Proxy URL parsing no longer leaks credentials; Tor control client hardened.
- 429 throttles kept out of content, network and overflow copy.
- Reset relaunch no longer passes app arguments to `cmd.exe`.

## [3.0.0] — Electron desktop line

### Added

- Electron + SolidJS desktop app.
- Single jailbreak popup with prompt packs and Auto JB, with the Wolfie default pack.
- Automatic egress routing through a loopback gateway (Cloudflare WARP over MASQUE / WireGuard).
- Egress router dialog with multiple backends and auto-continue after rotation.
- Community chip.

### Changed

- Usage reset reliability improvements.
- Fixed startup when a port is already busy.
- Chat sync fixes.

## [2.2.5]

### Fixed

- Database migration fix for `session_message`.
- Usage reset now surfaces errors.
- Jailbreak pack seeding fixed.
- `/jailbreak` auto-activate fixed.
- Invisible sent message fixed.

### Changed

- New app icon and UI polish.

## Earlier releases

`0.9.0` and earlier are documented on the [GitHub Releases](https://github.com/DiyonGamage/Wazi-Code/releases) page.

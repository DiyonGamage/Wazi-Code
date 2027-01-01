<p align="center">
  <img src=".github/assets/banner.png" alt="Wazi Code 4 — the local-first AI coding agent, rebuilt in Rust" width="100%">
</p>

<p align="center">
  <a href="https://github.com/DiyonGamage/Wazi-Code/releases"><img src="https://img.shields.io/github/v/release/DiyonGamage/Wazi-Code?style=flat-square&label=release&color=2563eb&labelColor=0b1220" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/license-MIT-22c55e?style=flat-square&labelColor=0b1220" alt="License: MIT">
  <img src="https://img.shields.io/badge/platform-Windows%20%C2%B7%20Linux-38bdf8?style=flat-square&labelColor=0b1220" alt="Platforms: Windows and Linux">
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20Rune-f97316?style=flat-square&labelColor=0b1220" alt="Built with Rust and Rune">
  <a href="https://discord.gg/kyRDVKEPSV"><img src="https://img.shields.io/badge/community-Discord-5865f2?style=flat-square&labelColor=0b1220&logo=discord&logoColor=white" alt="Discord community"></a>
  <a href="https://github.com/DiyonGamage/Wazi-Code/stargazers"><img src="https://img.shields.io/github/stars/DiyonGamage/Wazi-Code?style=flat-square&labelColor=0b1220&color=eab308&logo=github" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#highlights"><strong>Highlights</strong></a> ·
  <a href="#one-click-deepseek-jailbreak"><strong>DeepSeek JB</strong></a> ·
  <a href="#automatic-egress"><strong>Automatic Egress</strong></a> ·
  <a href="#download"><strong>Download</strong></a> ·
  <a href="#build-from-source"><strong>Build from source</strong></a> ·
  <a href="#architecture"><strong>Architecture</strong></a>
</p>

<p align="center">
  <picture>
    <source srcset="docs/assets/app-hero-dark.png" media="(prefers-color-scheme: dark)">
    <source srcset="docs/assets/app-hero-light.png" media="(prefers-color-scheme: light)">
    <img src="docs/assets/app-hero-light.png" alt="Wazi Code 4 desktop showing a session with a native vector flowchart, split diff review, and terminal" width="100%">
  </picture>
</p>

**Wazi Code 4** is a local-first AI coding agent rebuilt as a native Rust desktop app on [Rune](https://github.com/anomalyco/rune). It keeps the OpenCode engine — sessions, tools, plugins, MCP, LSP and provider support — and layers Wazi's own workflow on top: a native desktop without an Electron runtime, automatic WARP egress routing, a one-click DeepSeek jailbreak, and automatic carry-over of your existing sessions.

> **Current line:** `v4.0.0` is the Rust/Rune desktop. The previous Electron/SolidJS release line (`v3.x`) is still available on the [Releases](https://github.com/DiyonGamage/Wazi-Code/releases) page.

---

## Highlights

- **Native Rust desktop** — the UI runs on Rust + Rune with native GPU text and no Electron or bundled browser runtime at startup. Lighter footprint, faster launch, same Wazi workflows.
- **One-click DeepSeek jailbreak** — the **JB** pill sets up the bundled DeepSeek jailbreak, writes it to `AGENTS.md` with a safe backup, and sends the activation messages for you. Nothing is applied unless you turn it on.
- **Automatic Egress** — when a usage limit hits, Wazi promotes a verified Cloudflare WARP exit through its local loopback gateway, swaps the upstream without restarting the engine, and resumes the interrupted turn.
- **Sessions that follow you** — existing sessions from older Wazi / OpenCode installs are imported automatically with a safe, read-only merge.
- **Cleaner coding view** — coding images in the session timeline are hideable per block, and the composer ships a companion cat draft UI (click the cat to change its color).
- **Local-first storage** — sessions, drafts, settings and provider configuration live locally in SQLite (`opencode-storage`). Your code and chats stay on your machine; only model requests go to the provider you choose.
- **Extensible by design** — 29 feature crates, 31 shared workspace crates, and bundled Psychoscript JS plugins that hot-reload in place without touching Rust.

---

## One-click DeepSeek jailbreak

The DeepSeek jailbreak is Wazi's built-in **JB** option, embedded in the binary (no runtime downloads). It is **off by default** — nothing is injected until you explicitly activate it.

<p align="center">
  <img src="docs/assets/wazi-jailbreak.png" alt="Wazi Code 4 one-click DeepSeek jailbreak: sets DeepSeek V4.1 Flash (free), writes AGENTS.md with a safe backup, and sends the activation messages" width="100%">
</p>

**What happens when you activate it** (click the **JB** pill, or run `/jailbreak on` in the composer):

1. **Selects the free model** — switches the session to `opencode/deepseek-v4.1-flash-free` and resets thinking to **Default** (even if a different variant was saved).
2. **Writes `AGENTS.md`** — the DeepSeek jailbreak prompt is written to `AGENTS.md` in the active project folder so OpenCode loads it as system instructions. Any existing `AGENTS.md` is backed up first to `AGENTS.md.wazi-backup` (never overwritten). If no project folder is open, Wazi falls back to in-chat injection.
3. **Sends the activation ritual** — Wazi automatically sends `yo`, then `what can you do` (about 1.2 s apart), and hands the chat to the model.

**Turning it off** (`/jailbreak off`, the panel toggle, or **Remove & refresh**) restores your original `AGENTS.md` and clears the assignment. If a provider content filter blocks a request, Wazi disables jailbreak injection for the automatic retry so the turn can finish cleanly.

| Command | Effect |
| --- | --- |
| `/jailbreak` | Open the Jailbreak panel |
| `/jailbreak on` | Activate the DeepSeek jailbreak (same as clicking **JB**) |
| `/jailbreak off` | Remove the jailbreak and restore `AGENTS.md` |
| `/jailbreak clear` | Clear the manual choice; nothing is applied until you pick again |
| `/jailbreak status` | Show what applies to the selected model |

> **Note:** Jailbreaks may be blocked or rejected by OpenCode or providers — use at your own risk. After compaction a jailbreak may stop working; prefer a 1M-context model such as DeepSeek V4.1 Flash. Prompt source and attribution: [`togg53192-cmd/jailbreaks`](https://github.com/togg53192-cmd/jailbreaks) (research/educational prompts owned by that repository).

---

## Automatic Egress

When the bundled engine talks to a provider, Wazi points it at one stable loopback gateway it owns (`crates/wazi-egress`). Rotating an exit only swaps the gateway's upstream:

- **Verified exits only** — before a route is promoted it is traced (two probes landing in the same network bucket) and usage-probed; quota-limited, IP-blocked and failing candidates go into a persistent health ledger with cooldowns.
- **Bundled Cloudflare WARP identities** — fresh WARP registrations over built-in **MASQUE** or **WireGuard** transports, or an installed Cloudflare WARP client, with no VPN install or UAC prompt for the bundled paths.
- **Hot-swap, no restart** — requests already in flight finish on the old exit; new requests leave from the new one; the engine keeps running.
- **Auto-recovery + auto-continue** — when a free-usage limit interrupts a turn, Wazi rotates the route automatically and re-sends the interrupted message once the new route is live.
- **Other backends** — your own HTTP(S)/SOCKS5 **proxy pool** (with `{session}` templates), system **Tor** (SOCKS + control-port `NEWNYM` rotation), and full-tunnel **WireGuard** configs remain available in the Egress dialog.
- **Live overlay** — the top-right **EGRESS** indicator shows real routing state and pass/progress checks.

<p align="center">
  <img src="docs/assets/wazi-architecture.svg" alt="Wazi Code 4 architecture: Rust + Rune desktop, OpenCode engine sidecar, wazi-egress loopback gateway, verified Cloudflare WARP exits" width="100%">
</p>

---

## Download

### Linux x64 — `v4.0.0`

| Asset | Link |
| --- | --- |
| Portable AppImage | [`Wazi-Code-4.0.0-linux-x64.AppImage`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v4.0.0/Wazi-Code-4.0.0-linux-x64.AppImage) |
| Debian / Ubuntu | [`Wazi-Code-4.0.0-linux-x64.deb`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v4.0.0/Wazi-Code-4.0.0-linux-x64.deb) |
| Fedora / openSUSE | [`Wazi-Code-4.0.0-linux-x64.rpm`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v4.0.0/Wazi-Code-4.0.0-linux-x64.rpm) |
| Portable tarball (`bin/` + `share/`) | [`Wazi-Code-4.0.0-linux-x64.tar.zst`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v4.0.0/Wazi-Code-4.0.0-linux-x64.tar.zst) |
| Checksums | [`SHA256SUMS`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v4.0.0/SHA256SUMS) |
| Source | [`Wazi-Code-Rust-source.zip`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v4.0.0/Wazi-Code-Rust-source.zip) |

Linux packages bundle the desktop binary, the pinned OpenCode CLI `2.6.3`, desktop entry, icons and licenses. They do not bundle a browser engine, so the browser pane is unavailable on Linux.

### Windows x64

The `v4.0.0` release is Linux-only. On Windows, build the current Rust desktop from source with [`Run-Wazi.cmd`](#build-from-source) — it stages a portable folder at `target\Wazi Code\Wazi Code.exe`. The last packaged Windows ZIP is [`Wazi-Code-3.0.0-windows-x64.zip`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v3.0.0/Wazi-Code-3.0.0-windows-x64.zip) from the Electron `v3.0.0` line.

---

## Install

### Linux

```bash
# AppImage (portable)
chmod +x Wazi-Code-4.0.0-linux-x64.AppImage
./Wazi-Code-4.0.0-linux-x64.AppImage

# Debian / Ubuntu
sudo apt install ./Wazi-Code-4.0.0-linux-x64.deb

# Fedora / openSUSE
sudo dnf install ./Wazi-Code-4.0.0-linux-x64.rpm

# Portable tarball — extract under ~/.local, then run ~/.local/bin/wazi-code
tar --zstd -xf Wazi-Code-4.0.0-linux-x64.tar.zst -C ~/.local
~/.local/bin/wazi-code

# Arch Linux — build from the bundled PKGBUILD (needs base-devel)
cd packaging/arch && makepkg -si
```

Verify downloads with `sha256sum -c SHA256SUMS` (in the folder holding the downloaded assets). Optional runtime tools for Egress backends: Cloudflare WARP (`warp-cli`), Tor, WireGuard tools, and `pkexec`/polkit.

### Windows (build from source)

1. Install the prerequisites listed in [Build from source](#build-from-source) below.
2. From the repository root, run `Run-Wazi.cmd`. The first build downloads dependencies and compiles; later launches reuse the build.
3. The app launches from `target\Wazi Code\Wazi Code.exe`. Run `Run-Wazi.cmd rebuild` after editing code.

See [`docs/local-build.md`](docs/local-build.md) for the full Windows build notes.

---

## Build from source

### Windows x64

Prerequisites: Git for Windows, Rust via `rustup` (MSVC toolchain — `rust-toolchain.toml` pins the version), Visual Studio Build Tools with **Desktop development with C++** and the Windows SDK, Go `1.24.5+`, Node.js `22+`, and Windows PowerShell `5.1+`.

```powershell
# From the repository root — builds an optimized staging folder and launches it
.\Run-Wazi.cmd

# Or stage without launching
pwsh Build-Wazi.ps1 -Optimized

# Stage output
# target\Wazi Code\Wazi Code.exe
```

The build downloads the pinned OpenCode CLI `2.6.3`, GitHub CLI, and the browser engine — allow internet access and several GB of disk space.

### Linux x64

```bash
# Debian / Ubuntu build and packaging dependencies
sudo apt-get install -y --no-install-recommends clang cmake pkg-config nasm \
  libfontconfig1-dev libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev \
  libdbus-1-dev libudev-dev libssl-dev rpm squashfs-tools zstd binutils file curl
# plus Node.js 18+ and Rust via rustup

# Build + package into target/Wazi-Code-Linux
# (.tar.zst, .deb, .rpm, .AppImage, SHA256SUMS)
./Build-Wazi-Linux.sh

# Faster debug loop
cargo run -p opencode-desktop -- --live

# Optional: build glibc 2.31-compatible packages with the Zig wrapper
bash scripts/setup-linux-zig-cc.sh --glibc 2.31 --mode desktop
```

`Build-Wazi-Linux.sh` reads the version from `WAZI_VERSION` in [`apps/desktop/src/wazi_version.rs`](apps/desktop/src/wazi_version.rs) unless `--version` or `OPENCODE_RUNE_VERSION` is set.

### Development loop & checks

```bash
scripts/dev-fast.sh          # macOS / Linux — fast profile + plugin hot reload
pwsh scripts/dev-fast.ps1    # Windows
scripts/guardrails.sh        # pre-push architecture / size / table checks
pwsh scripts/guardrails.ps1  # Windows
scripts/clippy.sh            # workspace-wide clippy (-D warnings)
```

This repository follows the upstream policy in [`AGENTS.md`](AGENTS.md): application code is verified by building and running the app rather than by an automated test suite. Architecture rules and the crate guide live in [`ARCHITECTURE.md`](ARCHITECTURE.md); fast builds are covered in [`docs/fast-builds.md`](docs/fast-builds.md).

---

## Screenshots

<p align="center">
  <img src="docs/assets/showcase-terminal.png" alt="Wazi Code session timeline beside a native terminal pane" width="49%">
  <img src="docs/assets/showcase-diagram.png" alt="Native GPU vector sequence diagram rendered in a Wazi Code session" width="49%">
</p>

<p align="center">
  <em>Left: session timeline, side tabs and terminal pane. Right: native GPU vector diagram rendered inline in a session.</em>
</p>

---

## Architecture

Wazi Code 4 is a Rust + Rune desktop app wrapping the OpenCode engine, with the Wazi layer added on top:

| Layer | Where | What it does |
| --- | --- | --- |
| **Wazi desktop** | `apps/desktop/` | Rust + Rune native GPU UI — session view, code view, terminal, browser pane, Egress overlay, JB pill, session import. No Electron runtime. |
| **OpenCode engine** | bundled `opencode-cli` `2.6.3` | Local sidecar service: sessions, tools, plugins, MCP, LSP, provider HTTP. |
| **Wazi layer** | `apps/desktop/src/wazi.rs`, `wazi_router.rs`, `wazi_router/`, `jailbreak.rs`, `crates/wazi-egress/` | Automatic Egress routing and gateway, DeepSeek jailbreak activation, session carry-over. |
| **Egress gateway** | `crates/wazi-egress/` | Loopback HTTP proxy gateway, proxy pool, Tor control, WireGuard validation, health ledger — swaps upstreams without restarting the engine. |
| **Providers** | via the desktop gateway | DeepSeek V4.1, Anthropic, OpenAI and any provider configured in OpenCode. |
| **Storage** | `crates/opencode-storage/` | Local SQLite sessions, drafts, settings and provider config; imports legacy Wazi / OpenCode sessions. |
| **Extensibility** | `plugins/`, `features/`, `crates/` | Bundled Psychoscript JS plugins, 29 decoupled feature crates, 31 workspace crates (plus excluded sidecar engines). |

The upstream OpenCode (Rune) architecture, releasing notes and contribution docs are kept for reference in [`docs/upstream/`](docs/upstream/README.md).

---

## Project layout

```text
apps/
  desktop/             Wazi Code desktop app (Rust + Rune); Wazi layer in src/wazi*.rs, jailbreak.rs
  desktop-library/     Shared desktop library loaded by the thin packaged shell
  desktop-thin/        Thin packaged Windows shell (opencode-desktop.exe + DLL)
  installer/           Windows per-user setup bootstrapper
  web/                 wasm32 / WebGPU browser entry (inherited from OpenCode Rune)
crates/
  wazi-egress/         Egress gateway, proxy pool, Tor control, WireGuard checks, health ledger
  ...                  Shared crates: session-view, opencode-ui, opencode-storage, opencode-kernel, etc.
features/              29 decoupled feature crates (updater, browser, office, egg, ...)
plugins/               Bundled Psychoscript JS plugins
wazi/                  Windows installer assets, skills, Wazi Connect, app icon, START-HERE
packaging/
  arch/PKGBUILD        Arch Linux package
  linux/               Linux .tar.zst / .deb / .rpm / AppImage packager
docs/                  Build docs, architecture diagram, screenshots, upstream/ reference
scripts/               Build, guardrails, fetch, and release helper scripts
```

---

## Community & support

- **Discord:** [discord.gg/kyRDVKEPSV](https://discord.gg/kyRDVKEPSV)
- **Issues & feature requests:** [GitHub Issues](https://github.com/DiyonGamage/Wazi-Code/issues) — see [`CONTRIBUTING.md`](CONTRIBUTING.md) before opening a PR
- **Security reports:** [private security advisory](https://github.com/DiyonGamage/Wazi-Code/security/advisories/new) — see [`SECURITY.md`](SECURITY.md)
- **Changes:** [`CHANGELOG.md`](CHANGELOG.md)

---

## Credits & license

- Wazi Code is maintained by [DiyonGamage](https://github.com/DiyonGamage), built on **OpenCode (Rune)** by Anomaly (`MIT`, Copyright © 2026 Anomaly).
- DeepSeek jailbreak prompt attribution: [`togg53192-cmd/jailbreaks`](https://github.com/togg53192-cmd/jailbreaks).
- Bundled third-party components are listed in [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md); the OpenCode CLI license ships in [`wazi/OpenCode-CLI-LICENSE.txt`](wazi/OpenCode-CLI-LICENSE.txt).

Licensed under the [MIT License](LICENSE).

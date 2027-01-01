<p align="center">
  <img src=".github/assets/banner.svg" alt="Wazi Code 3" width="100%">
</p>

**Wazi Code 3** — local-first AI coding agent for Windows and Linux. Automatic Egress rotation, zero-setup usage reset, bundled WARP tunnels.

## Download

| Platform | Asset |
| --- | --- |
| Windows x64 | [`wazicode-desktop-win-x64.exe`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v3.0.0/wazicode-desktop-win-x64.exe) |
| Linux x64 (deb) | [`Wazi-Code-3.0.0-linux-x64.deb`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v3.0.0/Wazi-Code-3.0.0-linux-x64.deb) |
| Linux x64 (portable) | [`Wazi-Code-3.0.0-linux-x64.tar.gz`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v3.0.0/Wazi-Code-3.0.0-linux-x64.tar.gz) |
| Checksums | [`SHA256SUMS`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v3.0.0/SHA256SUMS) |

## Install

**Windows:** run [`wazicode-desktop-win-x64.exe`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v3.0.0/wazicode-desktop-win-x64.exe).

**Linux:** `sudo apt install ./Wazi-Code-3.0.0-linux-x64.deb` or extract the tar.gz and run `./wazicode-linux-x64/ai.wazicode`.

## What's in 3

- **Automatic Egress** — on a usage limit, verifies and promotes a fresh Cloudflare WARP-based exit through a local gateway, then resumes the interrupted turn automatically. Three working methods ship bundled: installed WARP, WARP built-in (MASQUE), WARP built-in (WireGuard). Three full passes, hard-bounded checks.
- **Zero-setup usage reset** — same bundled routes, no VPN install or UAC prompt.
- **Auto JB** — always-visible pill sets the bundled pack, free model, and thinking level in one click.

## Source tree

This repository's `main` branch contains the `0.9.0` Rune native Rust desktop source (`apps/desktop`, `crates/wazi-egress`, `wazi/connect`). Prebuilt `v3.0.0` releases ship Electron binaries from a separate source tree.

[Release notes](https://github.com/DiyonGamage/Wazi-Code/releases/tag/v3.0.0) · [Community](https://discord.gg/kyRDVKEPSV) · MIT

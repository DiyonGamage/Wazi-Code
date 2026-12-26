<p align="center">
  <img src=".github/assets/banner.svg" alt="Wazi Code 2.2.5 — Your AI coding agent, unlocked." width="100%">
</p>

<p align="center">
  <a href="https://github.com/DiyonGamage/Wazi-Code/releases/latest"><img src="https://img.shields.io/github/v/release/DiyonGamage/Wazi-Code?style=for-the-badge&label=latest&color=8b5cf6&logo=github&logoColor=white" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/Windows-x64-38bdf8?style=for-the-badge&logo=windows11&logoColor=white" alt="Windows x64">
  <img src="https://img.shields.io/badge/Linux-x64-f472b6?style=for-the-badge&logo=linux&logoColor=white" alt="Linux x64">
  <img src="https://img.shields.io/badge/license-MIT-94a3b8?style=for-the-badge" alt="MIT License">
</p>

<p align="center">
  <strong>Fast, local-first AI coding agent for Windows and Linux.</strong><br>
  Bundled prompt pack · One-command <code>/jailbreak</code> activation · DeepSeek V4.1 Flash ready out of the box.
</p>

---

## Download Wazi Code 2.2.5

| Platform | File | How to run |
| --- | --- | --- |
| **Windows x64** | [`Wazi-Code-2.2.5-windows-x64.zip`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v2.2.5/Wazi-Code-2.2.5-windows-x64.zip) | Extract the whole ZIP, double-click `Install.bat` |
| **Linux x64 (Debian/Ubuntu)** | [`Wazi-Code-2.2.5-linux-x64.deb`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v2.2.5/Wazi-Code-2.2.5-linux-x64.deb) | `sudo apt install ./Wazi-Code-2.2.5-linux-x64.deb` |
| **Linux x64 (portable)** | [`Wazi-Code-2.2.5-linux-x64.tar.gz`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v2.2.5/Wazi-Code-2.2.5-linux-x64.tar.gz) | Extract, then run `./wazicode-linux-x64/ai.wazicode` |
| **Prompt pack add-on** | [`Wazi-Code-2.2.5-jailbreak-pack.zip`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v2.2.5/Wazi-Code-2.2.5-jailbreak-pack.zip) | Optional manual copy of the bundled default pack |
| **Checksums** | [`SHA256SUMS`](https://github.com/DiyonGamage/Wazi-Code/releases/download/v2.2.5/SHA256SUMS) | Verify your download below |

> The Windows installer is per-user: it installs to `%LOCALAPPDATA%\Programs\Wazi Code`, creates Start Menu and Desktop shortcuts, and needs **no admin rights**.

---

## What's new in 2.2.5

- 🔓 **Built-in prompt pack** — `ritmada.md` ships inside the app and is seeded into `%APPDATA%\ai.wazicode.desktop\jailbreaks\prompts\` on first use. No extra ZIP needed.
- ⚡ **`/jailbreak` does the whole setup** — applies the pack as `AGENTS.md`, switches the session to **DeepSeek V4.1 Flash (Free)** with **Default** thinking, and sends `yo` to start the chat immediately.
- 💬 **Fixed invisible sent messages** — your message appears the moment you send it, not after the assistant replies.
- 🎨 **New Wazi Code icon** — slate tile and violet-to-cyan `W` across Windows, dock, store and installer assets.
- ✨ **Cleaner UI** — softer selection color, slimmer scrollbars, rounder composer card and toolbar pills.
- 🭧 **Polished title card** — subtle Cinzel wordmark on new sessions.

## Quick start

1. Download the archive for your platform from [Releases](https://github.com/DiyonGamage/Wazi-Code/releases/latest).
2. Install with `Install.bat` on Windows (or your package manager on Linux).
3. Open a project and start chatting, or run `/jailbreak` and the app sets up the bundled pack and starts a ready-to-chat session.

### Verify your download

```powershell
# Windows PowerShell
Get-FileHash .\Wazi-Code-2.2.5-windows-x64.zip -Algorithm SHA256
```

```bash
# Linux
sha256sum -c SHA256SUMS
```

Expected Windows hash: `7a11d162cfc11a2e3023b311e218d88eb81c941eb49364642a207e924985f9cb`

---

## Why Wazi Code?

| | |
| --- | --- |
| **Local-first** | Sessions, drafts and settings live on your machine. |
| **One-command setup** | `/jailbreak` wires the prompt pack, model and thinking level in a single step. |
| **Cross-platform** | Windows x64 and Linux x64 builds from the same release. |
| **Minimal interface** | Quiet dark chrome that keeps focus on your conversation and code. |
| **Transparent** | Open source, MIT licensed, with published checksums for every asset. |

---

## Repository status

This repository hosts the **Wazi Code 2.2.5 desktop releases**. The main branch contains the original Wazi Code source snapshot; prebuilt binaries and release notes are published under [Releases](https://github.com/DiyonGamage/Wazi-Code/releases).

## License

MIT — see [LICENSE](LICENSE).

# Local build — Wazi Code 4 on Windows x64

This guide covers building the native Rust + Rune desktop app on Windows. For Linux, see the [README](../README.md#build-from-source) (`Build-Wazi-Linux.sh`).

## 1. Prepare the machine

Extract the source archive to a short, writable path such as `C:\src\Wazi-Code` (or clone the repository). Keep the hidden `.cargo` folder and the rest of the source together. If you only want to use Wazi and not build it, use a packaged release from [GitHub Releases](https://github.com/DiyonGamage/Wazi-Code/releases) instead.

Install once:

| Tool | Notes |
| --- | --- |
| **Visual Studio Build Tools** | Select **Desktop development with C++** and the Windows SDK |
| **Git for Windows** | `git` must be on `PATH` |
| **Rust** | Install via [rustup](https://rustup.rs/) with the MSVC toolchain. `rust-toolchain.toml` pins the version |
| **Go** | `1.24.5` or newer (builds `Wazi Connect.exe`) |
| **Node.js** | `22` or newer (downloads the pinned OpenCode CLI and browser assets) |
| **PowerShell** | Windows PowerShell `5.1` or newer |

## 2. Build and launch

From the source root:

```powershell
.\Run-Wazi.cmd
```

`Run-Wazi.cmd` checks the required tools, runs `Build-Wazi.ps1 -Optimized`, and launches the app when the build succeeds. Leave the window open during the first build.

- **Build output:** `target\Wazi Code\Wazi Code.exe` (with `Wazi Connect.exe`, `opencode-cli.exe`, `gh.exe`, `Browser\` and license/readme files staged beside it).
- **After editing code:** close Wazi and run `Run-Wazi.cmd rebuild`.
- **Stage without launching:** `pwsh Build-Wazi.ps1 -Optimized`.

The build needs internet access. It downloads dependencies and pinned components, including the terminal library, the Chromium browser bundle, GitHub CLI, and the OpenCode CLI `2.6.3`. Allow several GB of disk space — downloaded components are not rebuilt locally. The first compile can take a long time; later launches reuse the build.

> PowerShell execution policy blocks `.ps1` files on some machines. Use a trusted development environment where local scripts are permitted rather than disabling Windows security.

## 3. Notes

- **Version:** `Build-Wazi.ps1` sets `OPENCODE_RUNE_VERSION=4.0.0` and stages a portable folder. The app version string lives in [`apps/desktop/src/wazi_version.rs`](../apps/desktop/src/wazi_version.rs).
- **Unsigned build:** local builds are unsigned, so SmartScreen may show a warning. A local compile does not guarantee SmartScreen approval. If you hit a system stop error, record the Windows stop code before further diagnosis.
- **Logs:** `%LOCALAPPDATA%\wazi-code\Logs`. Settings and saved state live under `%APPDATA%\wazi-code` and the app's engine profile folder.
- **Linux:** on x86_64 or aarch64, run `./Build-Wazi-Linux.sh` from the source root after installing the packages listed in the README. Artifacts (`.tar.zst`, `.deb`, `.rpm`, `.AppImage`, `SHA256SUMS`) land in `target/Wazi-Code-Linux`. Arch users can also run `makepkg -si` in `packaging/arch`.

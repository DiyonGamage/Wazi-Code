# Contributing to Wazi Code

Thanks for helping improve Wazi Code. This project is a native Rust + Rune desktop app built around the OpenCode engine, so most contributions land in one of three places:

| Area | Where |
| --- | --- |
| **Wazi layer** — Egress routing, DeepSeek jailbreak, session import, version identity | `apps/desktop/src/wazi*.rs`, `apps/desktop/src/jailbreak.rs`, `crates/wazi-egress/` |
| **Desktop app** — UI, session view, terminal, code view, settings | `apps/desktop/`, `crates/session-view/`, `crates/opencode-ui/` |
| **Engine, plugins & features** — tools, providers, bundled plugins, feature crates | `features/`, `plugins/`, `crates/` (upstream OpenCode Rune conventions) |

## Before you start

- Search [existing issues](https://github.com/DiyonGamage/Wazi-Code/issues) and the [Discord](https://discord.gg/kyRDVKEPSV) first.
- For a bug, open an issue with the template — app version, platform, steps to reproduce and logs help a lot.
- For a larger feature or refactor, open an issue or start a discussion before writing code.
- Security issues go through a [private advisory](https://github.com/DiyonGamage/Wazi-Code/security/advisories/new), never a public issue. See [`SECURITY.md`](SECURITY.md).

## Build and run

### Windows x64

Prerequisites: Git, Rust via `rustup` (MSVC), Visual Studio Build Tools with the C++ workload and Windows SDK, Go `1.24.5+`, Node.js `22+`, PowerShell `5.1+`.

```powershell
.\Run-Wazi.cmd              # build optimized and launch
.\Run-Wazi.cmd rebuild      # rebuild after code changes
pwsh Build-Wazi.ps1 -Optimized   # stage only -> target\Wazi Code
```

Full notes: [`docs/local-build.md`](docs/local-build.md).

### Linux x64

```bash
sudo apt-get install -y --no-install-recommends clang cmake pkg-config nasm \
  libfontconfig1-dev libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev \
  libdbus-1-dev libudev-dev libssl-dev rpm squashfs-tools zstd binutils file curl
./Build-Wazi-Linux.sh       # build + package into target/Wazi-Code-Linux
cargo run -p opencode-desktop -- --live   # faster debug loop
```

### Faster iteration

```bash
scripts/dev-fast.sh          # macOS / Linux
pwsh scripts/dev-fast.ps1    # Windows
```

See [`docs/fast-builds.md`](docs/fast-builds.md) for build profiles, `sccache` and linkers.

## Checks before opening a PR

```bash
scripts/guardrails.sh          # architecture layers, file size, folder shape, tables
pwsh scripts/guardrails.ps1    # Windows
scripts/clippy.sh              # workspace clippy with -D warnings
```

- **Manual verification:** this repo follows the upstream policy in [`AGENTS.md`](AGENTS.md) — application code is verified by building and running the app, not by adding automated tests. Include what you ran and what you saw in the PR description.
- **Architecture & conventions:** read [`ARCHITECTURE.md`](ARCHITECTURE.md) and [`AGENTS.md`](AGENTS.md) before touching crate boundaries, features or plugins.
- **No secrets or personal paths:** never commit credentials, session data, real user paths or hostnames.

## Changing Wazi-specific behavior

- **Version bumps:** update `WAZI_VERSION` in `apps/desktop/src/wazi_version.rs` (and its assertion in the same file), then update the Arch `pkgver` and `sha256sums` in `packaging/arch/PKGBUILD` once the release tarball exists. Update `CHANGELOG.md` as well.
- **Egress:** gateway and rotation logic lives in `crates/wazi-egress/` and `apps/desktop/src/wazi_router/`. Keep health/verification behavior deterministic and document new backends in the README.
- **DeepSeek jailbreak:** activation, backup/restore of `AGENTS.md` and the activation queue live in `apps/desktop/src/jailbreak.rs`; the embedded prompt is `apps/desktop/src/jailbreak_data/deepseek.md`. Keep it strictly opt-in — nothing applied unless the user activates it.
- **Images and design assets:** put README graphics in `.github/assets/` and diagram/screenshot assets in `docs/assets/`. Render before committing and check both GitHub light and dark themes.

## Pull requests

- Keep PRs focused; one logical change per PR.
- Fill in the [PR template](.github/PULL_REQUEST_TEMPLATE.md) — summary, area, how you tested it.
- Include before/after screenshots or a short clip for UI changes.
- Reference the issue it closes (`Fixes #123`).
- By contributing, you agree your changes are licensed under the [MIT License](LICENSE).

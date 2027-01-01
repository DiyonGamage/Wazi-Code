# Security Policy

## Supported versions

| Version | Line | Supported |
| --- | --- | --- |
| `4.x` | Native Rust + Rune desktop (current `main`) | Yes |
| `3.x` and earlier | Legacy Electron / CLI releases | No — upgrade or report against `main` if still present |

## Reporting a vulnerability

Please report security issues privately through GitHub Security Advisories:

**https://github.com/DiyonGamage/Wazi-Code/security/advisories/new**

Do not open a public issue, discussion or Discord post for an unfixed vulnerability.

A useful report includes:

- affected version (`Wazi Code 4.0.0`, a commit on `main`, or a build from source),
- platform (Windows x64 / Linux x64 / Arch package),
- a concrete reproduction or proof of concept against a current build,
- impact and any suggested fix.

Reports must be reproducible. Automated scanner output or speculative reports without a working reproduction will be closed. We aim to acknowledge valid reports within a few business days and will keep you updated through the advisory thread as a fix is prepared.

## Scope

### In scope

- The Wazi desktop app (`apps/desktop/`) and Wazi layer: Egress router, loopback gateway, proxy/Tor/WireGuard helpers (`crates/wazi-egress/`), jailbreak activation and `AGENTS.md` backup/restore (`apps/desktop/src/jailbreak.rs`), session import, version/update identity.
- Build and packaging scripts in this repository (`Build-Wazi.ps1`, `Build-Wazi-Linux.sh`, `packaging/`, `wazi/connect/`, `wazi/Install-Wazi.ps1`).
- Handling of secrets and local data: proxy credentials in `egress.json` (redacted in UI and diagnostics), saved provider sign-ins, backups of `AGENTS.md`.

### Out of scope

| Category | Why / where to report |
| --- | --- |
| **Upstream OpenCode engine / CLI vulnerabilities** | Report to the OpenCode project (`anomalyco/opencode`) or OpenCode (Rune) (`anomalyco/opencode-rune`) if the issue is in the engine, CLI or upstream crates |
| **LLM provider data handling** | Requests go to the provider you configure; their policies govern that data |
| **Jailbreak prompt behavior or provider blocks** | Jailbreaks are opt-in and used at your own risk; providers may block or reject them |
| **Sandbox escapes** | The permission system is a UX guardrail, not a sandbox — see below |
| **Server mode access when you enable it** | Opt-in server mode is expected to be reachable; set `OPENCODE_SERVER_PASSWORD` |
| **External MCP servers and local plugins** | You choose what to install and configure; they are outside the trust boundary |
| **Edited local config / prompts** | Users control their own `AGENTS.md`, plugins and provider config |

## Threat model summary

- **Local-first desktop.** Wazi runs as a local desktop app and connects to an OpenCode engine sidecar and the model providers you configure. Sessions, drafts and settings are stored locally in SQLite.
- **No sandbox.** Like OpenCode, Wazi does not sandbox the agent. Permission prompts help you stay aware of file writes, shell commands and other tool calls, but they are not a security boundary. Run untrusted projects in a container or VM.
- **Egress routing.** Optional egress backends route provider traffic through a local loopback gateway. User-supplied proxy URLs and credentials are stored locally and shown redacted; diagnostics never include passwords. Cloudflare WARP, Tor and WireGuard are third-party tools with their own security models.
- **Jailbreak.** The DeepSeek jailbreak is off by default. Activating it writes an `AGENTS.md` in the active project (backing up an existing file first) and sends two activation messages. Disabling it restores the previous `AGENTS.md`.
- **Local builds are unsigned.** Release artifacts and locally built binaries are not code-signed; verify downloads against `SHA256SUMS` from the GitHub release and build from source if in doubt.

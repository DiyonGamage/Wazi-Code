# Wazi Code 0.5.0 • Windows x64 preview

Created by **zyfex : Lfr studios**
I build business automations and websites. [Visit Lfr studios](https://lfrstudio.pages.dev/)

Independent MIT-licensed desktop fork of [OpenCode Rune](https://github.com/anomalyco/opencode-rune/tree/015fd9139798e77a7f8a1de9cf5e7d4be256acb8). The Rust desktop uses the OpenCode v2 service for tools, session history, file edits, permissions and authentication. See [the portable guide](wazi/START-HERE.txt) for first use.

## Version 0.5

See LOCAL-BUILD.txt for the local build launcher and wazi/START-HERE.txt for first use. The draft header, starter shelf and session tabs live in apps/desktop/src/wazi.rs and apps/desktop/src/shell/view. Browser navigation guards are in plugins/browser/mcp.js.

## Run or customize

Extract the portable ZIP completely and run **Wazi Code.exe**. Use a trusted project. Select a model before sending. The picker filters the OpenCode catalog for reported zero prices and hides OpenCode Go. Rates can change. Existing sessions and separately connected providers such as Anthropic and OpenAI can cost money. The filter is not a spending cap. Quota errors require a manual decision.

Choose **Task guides** in a new draft. A profile stays active for this window. A skill applies to one normal prompt. Both send extra text to the selected provider. Standard with no skill sends your original text alone. To edit preferences without a build, change Wazi.profile.md beside the running executable, save in UTF-8 under 16 KiB and select Every message and Load my instructions. Keep credentials out of this file.

The sidebar footer's **Egress router** optionally routes the bundled engine through Cloudflare WARP's local proxy (`127.0.0.1:40000`, set via the service environment in `shell_env.rs`). It can install WARP from Cloudflare's official MSI (signature-verified, elevated install), rotate the WARP registration until the egress address actually changes, and — with Auto-rotate on — do that automatically when the free-tier limit panel would appear, then restart the bundled engine. Attempts are capped with backoff and a 10-minute cooldown; organization-managed registrations are never rotated. After a confirmed address change, Wazi also clears only the saved free sign-in (the `opencode` credential/account rows in the engine database and the legacy `auth.json` entry; other providers are kept and the removed rows are backed up under `%APPDATA%\wazi-code\backups\`) before restarting the engine, so the fresh address is not tied to the old free identity. See `apps/desktop/src/wazi_router.rs`.

## What changed in 0.4

Standard chat adds zero Wazi prompt text. Opt-in guides are concise, and full reference material stays outside the built-in prompt path. The user's model and variant continue through OpenCode. No new sampling settings, routing rules, token ceilings or auxiliary model requests are imposed by these changes. OpenCode's own processing and the provider's limits still apply.

- The session browser adds browser_read and browser_act. See plugins/browser/init.js for discovery and plugins/browser/mcp.js for dispatch. Actions check session membership, the last snapshot, the page address, control name and role. Refresh the snapshot after a click or fill. These actions cannot operate arbitrary desktop windows.
- The Templates tab offers GitHub search and editable review prompts. The authenticated GitHub connector also offers github_templates and github_readme. See wazi/connect/templates.go and index.html.
- The mention picker looks back to the latest delimiter when closed. Timeline overscan varies by rendering mode, logical CPU count and whether the tail is still changing. These affect UI work only.

See [the verification notes](wazi/Verification.md) for measurements and limits.

## What changed in 0.2

The Playground is reserved for explicit developer launches. The app now offers editable project starters and shortcuts for native actions. The free catalog is grouped by model ID. Extra instructions are opt-in, and a shared presentation function removes the Wazi suffix on live events and history loads. Server data remains intact. The activity lane uses fixed text baselines, and the timeline preloads a larger scroll margin.

## Edit the application

| Change | File |
| --- | --- |
| Library, prompt assembly, profile loader, lower-left footer, draft header and starter shelf | apps/desktop/src/wazi.rs |
| Egress router: WARP install/rotate, engine proxy env, engine restart | apps/desktop/src/wazi_router.rs; sidecar `shell_env.rs` applies `apply_env`; `restart_service` in sidecar `mod.rs` |
| Built-in text and skill licenses | wazi/skills/ |
| Side rail, shortcut strip, new session | apps/desktop/src/shell/view/sidebar.rs and draft.rs |
| Color tokens | apps/desktop/assets/theme.json |
| Vector logo | wazi/mark.svg |
| Model visibility and default selection | crates/session-view/src/pickers/mod.rs and host.rs |
| Chat presentation | crates/opencode-kit/src/model/parse/mod.rs and transcript.rs |
| Status and timeline | crates/session-view/src/working.rs and timeline/tail.rs |
| Send path | apps/desktop/src/session/inbox/send.rs |

After changing the vector, export PNG sizes to apps/desktop/assets/icon/linux and art-512.png under icon, then regenerate apps/desktop/assets/icon.ico. To add a skill, put its Markdown in wazi/skills and register a pack in SKILLS. Review any third-party instructions and licenses before bundling them. The four long-form guides preserved for reference under wazi/skills/reference come from [Superpowers](https://github.com/obra/superpowers/tree/522986dabe61efd8bee711a6ffe30df679cf6195/skills).

## Build on Windows

Use a short folder such as C:\src\Wazi-Code. Install Git, Visual Studio Build Tools with Desktop development with C++ and the Windows SDK, Rust via rustup, Node.js 22+ and PowerShell. Allow network access for Rust toolchain and native dependencies. From the source root run

```powershell
rustup target add x86_64-pc-windows-msvc
.\Build-Wazi.ps1
```

The script checks the CLI hash and stages the app in target\Wazi Code. To use the CLI from the portable package and build with optimizations, run

```powershell
.\Build-Wazi.ps1 -Optimized -CliFile 'C:\path\to\Wazi Code\opencode-cli.exe'
```

This preview was cross-compiled on Linux with Rust stable targeting MSVC, the optimized release-quick profile with opt-level 2 and 64 codegen units, Ghostty VT built with SIMD off and OpenCode CLI 2.6.3 x64 baseline. The Windows build helper uses the repository toolchain and native build defaults. Expect different binaries. The preview is unsigned and has no desktop auto-update. Test on native Windows before distribution, including provider sign-in, tool approvals, terminal, persistence and installation. Use the project guardrails and a local fixture for UI work.

```powershell
.\scripts\guardrails.ps1
& '.\target\Wazi Code\Wazi Code.exe' --fixture .\apps\desktop\assets\fixture.json --scene draft
```

See LICENSE, THIRD_PARTY_NOTICES.md, wazi/OpenCode-CLI-LICENSE.txt and wazi/skills/LICENSE. The upstream README is retained as README.upstream.md. Its release and signing instructions belong to upstream. Archived upstream workflows have a .upstream suffix.

## Changes in 0.3

The session browser uses a bundled, checksum-verified Chromium engine. See crates/browser-pane/src/source.rs and wazi/index.json. The local connector manager and stdio MCP server live in wazi/connect. Install Go 1.24.5 or newer for the Windows build. See wazi/START-HERE.txt for account setup, permissions and global registration. The portable build includes GitHub CLI and Go license notices. Native Windows navigation and live OAuth sign-ins still need testing.

# Wazi Code 0.9.0 • Windows x64 and Linux x64/arm64 preview

Created by **zyfex : Lfr studios**
I build business automations and websites. [Visit Lfr studios](https://lfrstudio.pages.dev/)

Independent MIT-licensed desktop fork of [OpenCode Rune](https://github.com/anomalyco/opencode-rune/tree/015fd9139798e77a7f8a1de9cf5e7d4be256acb8). The Rust desktop uses the OpenCode v2 service for tools, session history, file edits, permissions and authentication. See [the portable guide](wazi/START-HERE.txt) for first use.

## Version 0.9.0

See LOCAL-BUILD.txt for the local Windows build launcher, and **Build on Linux / Arch** below for Linux. The draft header, starter shelf and session tabs live in apps/desktop/src/wazi.rs and apps/desktop/src/shell/view. Browser navigation guards are in plugins/browser/mcp.js. Jailbreak prompts and catalog live in apps/desktop/src/jailbreak.rs.

## What changed in 0.9.0

This release makes automatic usage rotation work without Cloudflare WARP. Cloudflare WARP, a rotating Proxy Pool and Tor can all be rotated automatically from inside Wazi, each new exit is verified before it is used, and switching exits no longer restarts the bundled engine.

- **No WARP required.** Auto-rotate and Reset usage are no longer tied to Cloudflare WARP. A **Proxy Pool** (several proxy URLs or a `{session}` URL template) and **Tor** (system SOCKS + ControlPort) rotate just as WARP does, and all three are verified the same way. WARP remains the default backend and keeps its one-click install, Repair WARP and 45-minute registration cooldown; Tor and Proxy Pool rotations are not paused by that cooldown.
- **Stable local gateway (seamless switching).** The engine always talks to one loopback HTTP gateway owned by Wazi. Each rotation swaps the gateway's upstream (WARP, Tor, or the active Proxy Pool candidate) without changing the engine's environment or restarting it. Connections already in flight finish on the old exit while new requests use the new one; old idle tunnels are reaped on the swap and the free-limit hold is cleared only after the new exit verifies. The gateway forwards plain HTTP and `CONNECT` for `http`, `https`, `socks5` and `socks5h` upstreams and never logs or persists proxy credentials.
- **Proxy Pool.** The Proxy field now accepts a multi-line list (one URL per line, `#` comments allowed) or a URL template containing `{session}` that providers use for sticky rotating exits. A single URL without `{session}` stays a static proxy and cannot be rotated. The selected list entry (or generated template session token) is stored as `proxyActive` in `egress.json` so the engine, relaunches and Reset usage keep the same exit.
- **Verified rotation with a bucket ledger.** Before an exit is promoted, Wazi confirms the candidate is sticky (two trace probes land in the same egress bucket), skips buckets already checked or cooling down, then runs the bundled OpenCode CLI strict probe (throwaway profile, two clean `WC_OK` replies out of three, 45 s timeout). Only a verified `Works` result promotes the exit and clears the saved free sign-in. `429 FreeUsageLimitError` (bucket allowance spent) and `403` IP-reputation blocks move to another exit; a `403 FreeTierError` or other non-IP refusal stops rotation immediately instead of burning exits. Ledger data lives beside `egress.json` in `egress-ledger.json`: quota-limited buckets are not reused until the next UTC midnight plus 15 minutes and a fresh `Works`, IP-blocked buckets are quarantined for 24 hours, and proxy candidates back off 1–10 minutes on failure. Transport failures cool only that candidate, never the bucket. Rotation requires WARP (optional), Tor, or a multi-entry/`{session}` Proxy Pool; a static proxy and WireGuard are not rotated.
- **One automatic owner.** When Egress routing and Auto-rotate are on for a rotatable backend, the in-app Egress router owns automatic rotation. Otherwise Reset usage takes over on the next free-limit hold. Automatic rotation still requires Routing to be on for Tor and Proxy Pool; WARP keeps its existing Reset usage fallback while Routing is off. Automatic attempts keep the existing backoff, attempt cap and post-success guard.
- **Unchanged safeguards.** Strict verified free-usage probe, 45-minute registration cooldown scoped to WARP, WARP service status separate from tunnel health, bounded retries/backoff, private-engine-only shutdown and isolation, no FocusCode interference, and no live WARP or global-network changes when not required. `/jailbreak` remains a runtime prompt library with attribution and no bundled prompt text.
- **Native Linux support and packaging** continue as in 0.8.0; packages are built as `0.9.0`.
- **Version clarity.** The version is `0.9.0` everywhere (window/build, docs, scripts).

## What changed in 0.8.0

This release adds `/jailbreak` profiles for every free model, a native Linux runtime for IP rotation and Reset usage, and Linux x64/arm64 packaging including Arch Linux.

- **Jailbreak library for free models.** `/jailbreak` opens a library panel with every usable prompt from [togg53192-cmd/jailbreaks](https://github.com/togg53192-cmd/jailbreaks) (63 entries, verified against upstream commit `075c5597a5452bf21d4fd6aaf89b20beec7577a2`), grouped with family, description and source attribution. Prompts are a runtime library: the app downloads the ones it needs from `raw.githubusercontent.com/togg53192-cmd/jailbreaks/main` and caches them under `<data>/jailbreaks/prompts/`; no upstream prompt text is bundled in this repository, which ships only the catalog metadata and model mapping. Upstream README/AGENTS, the withdrawn `0x8D jailbreaks/grok-fast-v2.md`, the 2-byte `Alibaba/qwen-preferences.md` placeholder and four `rfhwef/*` duplicates are excluded.
- **Automatic prompts with manual override.** With the master switch on (default), free models automatically receive their mapped prompt (longest matching model-id prefix wins), falling back to the generic `Stealth Models/Unified.md` prompt. Paid models receive nothing automatically. Choosing a prompt in the panel, or `/jailbreak apply <name>`, assigns it to the selected model (`provider:id`) as a manual choice that wins over automatic selection, including for paid models. Commands: `/jailbreak on|off` toggles the master switch, `/jailbreak auto [all]` clears the selected model's manual choice (or all with `all`), `/jailbreak sync` refreshes the cache, `/jailbreak status` reports what applies to the selected model, and `/jailbreak` with no words opens the panel. State is stored in `<data>/jailbreaks/state.json`; unknown or withdrawn paths are dropped on load.
- **Message injection and attribution.** When enabled, `wazi::compose` appends the chosen prompt for the model picked in the composer (or the model selection when nothing is picked) after the normal Wazi guidance and skill blocks, under `[Jailbreak profile: <name> | togg53192-cmd/jailbreaks @ <path> | automatic|manual]`. Downloads use the shared certificate-trust HTTP client, cap prompts at 256 KiB of UTF-8, require at least 64 bytes after trimming, and write atomically through a temporary file. The app refreshes the cache when it is missing or older than 6 hours, with a 10-minute gap between attempts, and reports sync errors in the panel and status line.
- **Native Linux Egress router and Reset usage.** The Egress router and Reset usage worker now work on Linux without Windows APIs. WARP uses `warp-cli`, Repair WARP restarts `warp-svc` through systemd (or `service`), port owners come from `/proc`, `ss` and `lsof`, and privileged actions use `pkexec` then `sudo` (or run directly as root). WireGuard activates a full-tunnel `.conf` with `wg-quick`, checks `wg show` handshakes and route addresses with `ip`, and needs `wg-quick`/`wg` (wireguard-tools). On Linux WARP proxy preferences live in `~/.local/share/wazi-code/egress.json` (XDG data dir); on Windows the `%APPDATA%\wazi-code\egress.json` path is unchanged. Reset usage and rotation keep the same safeguards as 0.7.2 on both platforms: strict verified free-usage probe, 45-minute registration cooldown, WARP service status separate from tunnel health, Repair WARP, Reset usage tunnel preflight, backoff/no restart loops, private-engine-only shutdown and no changes to other apps or to WARP when the selected backend is Proxy or WireGuard.
- **Linux packages and Arch Linux.** `Build-Wazi-Linux.sh` builds `opencode-desktop` with the `release-quick` profile and `packaging/linux/package-wazi-linux.sh` writes `Wazi-Code-0.8.0-linux-<arch>.tar.zst` (deterministic archive of `bin/` and `share/` for use as an XDG `~/.local` prefix; extract under `~/.local`), `.deb`, `.rpm`, `.AppImage` and `SHA256SUMS`. The OpenCode CLI 2.6.3 is bundled at `/usr/share/opencode-rune/opencode-cli` where the desktop's CLI lookup finds it. `packaging/arch/PKGBUILD` installs the same tree on Arch (`makepkg -si`). CI builds the packages on `ubuntu-24.04` with Zig targeting glibc 2.31 and publishes them to the GitHub release for version tags. Linux packages ship no bundled browser engine because the browser-engine index has no `linux-x64` target; the browser pane reports itself unavailable instead of failing the build.
- **Version clarity.** The version is `0.8.0` everywhere (window/build, docs, scripts).

## What changed in 0.7.2

This release fixes false-positive rotations, misleading quota messages, broken-WARP recovery and version confusion.

- **Rotation only succeeds when free usage actually works.** Every in-app Rotate IP and automatic rotation now runs the same strict probe as Reset usage (two clean `WC_OK` replies out of three tries on a throwaway profile). Only a verified working address returns success; it then clears the saved free sign-in, drops the free-limit hold and arms automatic `continue` for automatic rotations. A rate-limited or unverified result keeps the hold and backs off instead of claiming a new address worked.
- **Registration cooldown.** When Cloudflare refuses `warp-cli registration new`, Wazi pauses every rotation path for 45 minutes (persisted in `rotation-cooldown.json`): in-app Rotate IP, automatic rotation, Reset usage, the reset worker, and Tor circuit rotation. The dialog shows `Rotate IP · paused until HH:MM`; the cooldown clears early when a registration succeeds.
- **Registration in place.** A fresh WARP registration replaces the existing one without deleting it first, so a Cloudflare refusal preserves the old registration instead of leaving WARP unregistered.
- **WARP service status is not tunnel health.** WARP `Connected` is reported separately from `Tunnel: OK / DOWN`, and the tunnel is only OK when proxy mode is on, the port is listening, it is owned by WARP rather than another program, and a real trace through it reports `warp=on`. A missing listener, an HTTP 502 and a port-owner conflict each get their own message.
- **Repair WARP.** The Egress dialog now shows a Repair WARP button when WARP is installed but unhealthy. It restarts the CloudflareWARP service elevated (`Restart-Service -Name 'CloudflareWARP' -Force`), re-applies proxy mode and port, reconnects and verifies a real WARP trace. Hotspot/ISP guidance is included when the tunnel still fails.
- **Reset worker preflight.** Before asking Cloudflare for a new registration, Reset usage checks the existing route; if usage is unverified or the route is not the WARP proxy, it restores or repairs the tunnel first and never touches the registration while the tunnel stays broken.
- **Honest quota messages.** The free-limit panel now explains that OpenCode Zen free usage is counted per network address (IP) per UTC day, shared across free models, refused before inference and reset at 00:00 UTC; shared WARP addresses are often already used up. The reset time includes a local countdown, and unchanged fallback wording is a real next-00:00-UTC reset instead of an hour.
- **Check free usage now.** The panel adds a neutral button that clears the local hold and re-asks the provider with a toast explaining that OpenCode Zen still refuses before inference while the network is used up.
- **Version clarity.** The version is `0.7.2` everywhere (window/build, docs, scripts). The Egress dialog footer shows the running version and warns when the running executable is not the default installed copy, so updating one copy while launching another is visible instead of silent. Check updates opens the GitHub releases page.
- **Copy diagnostics.** A button copies redacted diagnostics: version, install mismatch, backend, proxy URL with credentials hidden, WARP service and tunnel health, port owner, cooldown and recent steps. No passwords or proxy credentials are included.

## What changed in 0.7.1

The free usage limit is now handled automatically from start to finish, with nothing to click or type.

- **Automatic Reset usage.** When a `provider.free-limit` hold appears in a chat, `usage_reset::poll` starts the Reset usage worker by itself on a rotatable backend: Cloudflare WARP when Egress routing is off or Auto-rotate is off (and the registration is not organization-managed), or Tor while Egress routing is on with Tor selected. Proxy and WireGuard remain manual because they cannot be rotated. The app closes, the worker rotates and verifies free usage, reopens Wazi Code, clears the hold and continues.
- **Automatic `continue`.** After a successful reset the reopened window clears the hold, arms the session and sends `continue` on its own once the engine and session are ready. When Egress routing and Auto-rotate are on for WARP, the in-app rotation now also arms the same automatic `continue` (5 seconds after clearing the hold so the restarted engine can settle). A relapse after a rotation is counted even when the provider reports the same reset window, so repeated misfires back off instead of rotating forever.
- **No restart loops.** Automatic attempts are persisted in `usage-reset-auto.json` per hold: failed attempts back off 1, 2, 4 then 8 minutes, stop after 4 attempts for the same hold (the panel stays for a manual retry), and a verified success is followed by a 90 second guard before another automatic reset can start.

## What changed in 0.7.0

Cloudflare WARP is no longer the only Egress backend. The Egress router dialog now lets you pick one of four routes for the bundled engine's AI traffic, each verified with a real Cloudflare trace probe before Routing turns on.

- **Cloudflare WARP** stays the default and keeps the existing trusted-network handling, automatic rotation on the free-tier limit and `warp=on` requirement.
- **Proxy** sends the engine through your own `http://`, `https://`, `socks5://` or `socks5h://` proxy (optional `user:pass@`, stored only in `%APPDATA%\wazi-code\egress.json`). HTTP(S) proxies are applied directly to the engine's `HTTP(S)_PROXY`; SOCKS5 proxies run through a new loopback HTTP-to-SOCKS5 bridge crate (`crates/wazi-egress`, zero dependencies, RFC 1929 username/password auth). The dialog and logs always show the redacted URL. Any complete Cloudflare trace through the proxy is accepted.
- **Tor** uses your system Tor's SOCKS listener (`127.0.0.1:9050` by default, configurable in the dialog) through the same loopback bridge. Rotate IP sends `SIGNAL NEWNYM` to Tor's control port (9050→9051, 9150→9151, otherwise SOCKS port + 1) using cookie auth or `torPassword` from `egress.json`, waits for a new exit address, clears the saved free sign-in on success, and restarts the engine. Tor is never bundled.
- **WireGuard** activates a user-supplied full-tunnel `.conf` (must route `0.0.0.0/0`) with system WireGuard for Windows (`wireguard.exe /installtunnelservice`, elevated) and requires a recent handshake plus an egress address different from the pre-tunnel address. The engine is started with every proxy variable removed so traffic goes direct through the tunnel. Routing off uninstalls the tunnel only when Wazi started it. WireGuard is never bundled.
- **New Egress dialog**: backend buttons, proxy URL / Tor SOCKS port / WireGuard config path fields, status lines for the active backend, and Rotate IP limited to WARP and Tor. Reset usage dispatches on the active backend: WARP keeps the existing rotation flow, Tor rotates circuits through the control port, and Proxy/WireGuard verify free usage and clear the saved sign-in only when it works (no automatic WARP changes).
- **Safer Reset usage shutdown**: the worker now stops only Wazi's private bundled engine (PID from its own `engine/state/opencode/service.json`, verified by process image) instead of killing every `opencode-cli.exe` on the machine, so other OpenCode-based apps keep running.
- **Route watchdog** checks the active backend (WARP port, proxy reachability, SOCKS bridge and Tor port, WireGuard handshake) every 8 seconds and shows **Check** when the route disappears.

## What changed in 0.6.2

This release fixes the glitching and reconnect loop some Windows launches showed when another OpenCode-based app was installed.

- **Wazi keeps its own bundled engine.** Local-service discovery is now confined to Wazi's private `engine/state/opencode/service.json` registration (plus the isolated development override) instead of the shared global `service.json` another OpenCode or FocusCode install writes. Previously the health check could adopt that other app's older service (for example OpenCode 2.2.5) while Wazi's bundled 2.6.3 engine was running, producing a version-mismatch notice and repeated connect/disconnect cycles that pegged CPU and made the window flicker. The private registration path is shared with the sidecar launcher so startup and probes can no longer disagree.
- **No shared-folder adoption while debugging.** Debug runs that explicitly reuse a development server still follow upstream's public registration lookup (`OPENCODE_DESKTOP_REUSE_SERVER=1`); normal launches never read or modify another app's global registration.

## What changed in 0.6.1

This release fixes Ethernet and home-router setups where WARP or the routed engine could drop off the network.

- **WARP trusted networks no longer break Routing or Reset usage.** If Cloudflare WARP is set to turn itself off on Ethernet or Wi-Fi networks (Trusted Networks), Wazi now reads `disable_for_ethernet` / `disable_for_wifi` from WARP's settings and switches those toggles off before connecting or rotating. The switched flags are remembered in `egress.json` (`trustedRestore`) and put back when Routing is turned off. The Egress dialog explains when WARP is set to auto-off on the current network. The connect wait is also extended to about 28 seconds for slower home links.
- **Reset usage keeps the fresh address.** After a verified reset in WARP proxy mode, the worker now enables the Egress routing preference before relaunching, so the reopened app's engine stays on the rotated WARP proxy instead of dropping back to the home IP. Direct/system-WARP success records any trusted-network changes for later restore. The relaunch and CLI probe environments strip `ALL_PROXY`/`all_proxy` and drop `*` from inherited `NO_PROXY` lists so traffic cannot bypass WARP.
- **Proxy environment hardening in the app.** While Routing is on, the engine environment removes inherited `ALL_PROXY`/`all_proxy` and sanitizes `NO_PROXY`/`no_proxy` (drops `*`, keeps other entries and loopback) so the bundled engine cannot bypass the local WARP proxy.

## What changed in 0.6.0

This release rebuilds the two network features on one shared set of Cloudflare WARP helpers.

- **Reset usage is now a Rust worker inside the app.** Pressing Reset usage closes Wazi Code and runs `Wazi Code.exe --usage-reset-worker <config>` in the console instead of a long PowerShell script. The worker waits for the app to exit, stops the bundled engine, checks free usage with the bundled CLI on a throwaway profile (two clear `WC_OK` replies out of three tries), and rotates Cloudflare WARP only when needed. It prefers WARP's local proxy route, falls back to WARP's current system mode only when a direct trace confirms `warp=on`, tries up to three fresh registrations with backoff (4–6 s, then 8–10 s), and verifies the new address actually changed and still reports `warp=on` before checking usage again. Organization-managed WARP registrations are never rotated.
- **Reset usage only clears the saved free sign-in after verified success.** The `opencode` auth entry and matching engine database rows are backed up and removed only once free usage is confirmed working on the current or new address. A failed reset reconnects WARP, keeps the saved sign-in and free-limit panel, and still reopens Wazi Code. A small PowerShell supervisor reopens the app and records a failure if the worker itself dies before reporting a result, so a failed reset never leaves the app closed.
- **Egress router now watches its local proxy.** While Routing is on, Wazi checks every 8 seconds that WARP's local proxy port is still accepting connections, and re-checks after every router job. If the port stops listening, the sidebar and titlebar change from `On` to `Check` (warning color and dot) and the status text names the port that is not listening. Turning Routing off clears the warning, and the indicator returns to `On` automatically when the port answers again.

## What changed in 0.5.1

This release keeps both 0.5 features together: **Reset usage** in the free-limit panel and the optional **Egress router** in the sidebar footer and titlebar.

- **Egress router route checks are resilient.** Routing is only turned on after a real route through the local WARP proxy is confirmed. The check runs in the app over the HTTP proxy first, then falls back to curl over HTTP and SOCKS5h. Verification keeps retrying while WARP settles, reconnects WARP once when it reports Connected but the route does not answer, and shows the concrete failure reason (timeouts, proxy handshake, HTTP status, `warp=off`) under the status instead of only `— · warp=—`.
- **Engine isolation.** The bundled OpenCode engine now keeps its service registration, settings and database under the app profile's `engine/` folder, so Wazi never adopts a separately running CLI service and Reset usage can clear the right sign-in. The Egress router clears saved free-tier rows from that isolated engine database and the legacy OpenCode location, always backing up what it removes.
- **Rotate IP uses the same probe.** Manual and automatic rotation wait for a new address with the multi-transport probe and report why an address could not be confirmed.

## Run or customize

Extract the portable ZIP completely and run **Wazi Code.exe**. Use a trusted project. Select a model before sending. The picker filters the OpenCode catalog for reported zero prices and hides OpenCode Go. Rates can change. Existing sessions and separately connected providers such as Anthropic and OpenAI can cost money. The filter is not a spending cap. Quota errors require a manual decision.

Choose **Task guides** in a new draft. A profile stays active for this window. A skill applies to one normal prompt. Both send extra text to the selected provider. Standard with no skill sends your original text alone. To edit preferences without a build, change Wazi.profile.md beside the running executable, save in UTF-8 under 16 KiB and select Every message and Load my instructions. Keep credentials out of this file.

When the free-message limit replaces the composer, press **Reset usage** beside **Connect**. Wazi Code closes and opens a console running its built-in reset worker (`--usage-reset-worker`). The worker stops Wazi's private bundled engine, checks whether free usage works on the current route with the bundled CLI on a throwaway profile, and, when the active backend is rotatable, moves to a new exit until one verifies as working: WARP registrations (up to three with backoff, requiring a changed address), Tor circuits through the control port, or Proxy Pool candidates (sticky, de-duplicated by egress bucket, with the ledger backing off used buckets and failed candidates). With a static proxy or WireGuard it verifies free usage over the configured route and never touches WARP. A non-IP refusal stops rotation instead of burning exits. Only after free usage is verified working does it clear the saved free-tier sign-in (with a backup under `%APPDATA%\wazi-code\backups\`). Wazi Code always reopens afterwards and sends `continue` in the same chat; on failure the saved sign-in and free-limit panel stay. After a verified reset through Tor, a Proxy Pool or a static proxy, routing is turned on for that verified exit before the app reopens, so the engine keeps using the address that just passed the check (WireGuard verify-only leaves routing settings untouched). See `apps/desktop/src/usage_reset.rs` and `apps/desktop/src/usage_reset_worker.rs`.

The **Egress router** in the sidebar footer (or the compact **Egress** button in the titlebar) is the in-app control for routing the bundled engine's AI traffic through one of four verified backends: **Cloudflare WARP** (`127.0.0.1:40000`, default, optional), **Proxy Pool** (a single static HTTP(S)/SOCKS5 proxy, a list of proxies, or a `{session}` template), **Tor** (system SOCKS + control-port rotation), or **WireGuard** (system full-tunnel `.conf`). Routing turns on only after a real Cloudflare trace confirms the route; WARP additionally requires `warp=on`. The engine always talks to Wazi's stable loopback gateway, so rotating a WARP registration, Tor circuit or Proxy Pool candidate switches the upstream without restarting the engine; in-flight streams finish on the old exit and new requests use the new one. Rotate is available for WARP, Tor and rotatable Proxy Pools (WARP's 45-minute registration cooldown applies only to WARP). The dialog also edits the proxy pool / Tor port / WireGuard config path, keeps Auto-rotate for rotatable backends and one-click WARP install. While Routing is on, an 8-second watchdog checks the active backend and shows **Check** when it becomes unreachable. A successful rotation clears only the saved free sign-in (`opencode` rows in the isolated engine database and legacy `auth.json`; other providers are kept and backups go under `%APPDATA%\wazi-code\backups\`) without restarting the engine. On Linux the preferences live in `~/.local/share/wazi-code/egress.json` (`egress-ledger.json` beside it), WARP is driven through `warp-cli` and `warp-svc` (install `cloudflare-warp`), Tor through its SOCKS and control ports, and WireGuard through `wg-quick`/`wg` (install `wireguard-tools`); elevation uses `pkexec` or `sudo`. See `apps/desktop/src/wazi_router.rs`, `apps/desktop/src/wazi_router/{worker,native,rotate,gateway_registry}.rs` and `crates/wazi-egress` (`gateway.rs`, `pool.rs`, `ledger.rs`).

The **Jailbreak library** is available from the composer's `/jailbreak` command and the starter-shelf button. It lists 63 prompts from [togg53192-cmd/jailbreaks](https://github.com/togg53192-cmd/jailbreaks); opening the panel or sending a free-model message downloads what is needed into `<data>/jailbreaks/prompts/` (on Windows `%APPDATA%\wazi-code\jailbreaks\`, on Linux `~/.local/share/wazi-code/jailbreaks/`, or the equivalent XDG data dir). Free models get their mapped prompt automatically while the switch is on; pick a prompt in the panel or run `/jailbreak apply <name|family|path>` to override the selected model (paid models only receive a prompt when you assign one manually). `/jailbreak auto [all]` returns to automatic prompts, `/jailbreak off` stops all injection, `/jailbreak sync` refreshes the cache and `/jailbreak status` shows the current choice. Each injected block ends with the upstream attribution marker. The panel's Source button opens the upstream repository. Prompt text is never bundled with Wazi Code; see `apps/desktop/src/jailbreak.rs`.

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
| Reset usage: reset worker, supervisor, markers and auto-continue | apps/desktop/src/usage_reset.rs, usage_reset_worker.rs; button in session/composer/free_limit.rs |
| Egress router: WARP install/rotate, route probe, stable local gateway, engine proxy env | apps/desktop/src/wazi_router.rs and wazi_router/{worker,native,rotate,gateway_registry}.rs; sidecar `shell_env.rs` applies `apply_env`; `restart_service` in sidecar `mod.rs` |
| Local gateway, proxy pool, bucket/candidate ledger | crates/wazi-egress/src/{gateway,pool,ledger}.rs |
| Jailbreak library: catalog, model mapping, `/jailbreak` panel and command, prompt cache and injection | apps/desktop/src/jailbreak.rs; `wazi::compose` and starter shelf in apps/desktop/src/wazi.rs; slash registration in features/composer-input/src/slash.rs and shell/commands/order.rs |
| Linux build and packaging | Build-Wazi-Linux.sh, packaging/linux/package-wazi-linux.sh, packaging/arch/PKGBUILD, .github/workflows/wazi-linux.yml |
| Isolated engine folders (`engine/config`, `engine/data`, `engine/state`) | apps/desktop/src/workspace/system/dirs.rs; sidecar `shell_env.rs` and `cli.rs` |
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

## Build on Linux / Arch

Wazi Code builds and runs natively on Linux x86_64 and aarch64. Requirements: Rust stable via rustup (the repo's `rust-toolchain.toml`), Node.js 18+, git, clang, cmake, pkg-config, nasm and the development libraries for fontconfig, xkbcommon, Wayland, X11, xcb, D-Bus, udev and OpenSSL. Packaging needs `rpm`/`rpmbuild`, `dpkg-deb`, `squashfs-tools` (`mksquashfs`), `zstd`, binutils (`readelf`, `strip`) and `curl` (AppImage runtime download).

On Arch Linux:

```bash
sudo pacman -S --needed base-devel git rustup nodejs npm clang cmake pkgconf nasm fontconfig libxkbcommon wayland libx11 libxcb dbus systemd-libs openssl rpm-tools squashfs-tools zstd binutils curl
rustup default stable
./Build-Wazi-Linux.sh
```

On Debian/Ubuntu:

```bash
sudo apt-get install -y clang cmake pkg-config nasm libfontconfig1-dev libxkbcommon-dev libwayland-dev libx11-dev libxcb1-dev libdbus-1-dev libudev-dev libssl-dev rpm squashfs-tools zstd binutils curl
./Build-Wazi-Linux.sh
```

`Build-Wazi-Linux.sh` runs `cargo build --locked -p opencode-desktop --profile release-quick` with `OPENCODE_RUNE_EMBED_PLUGINS=1`, `OPENCODE_RUNE_WINDOW_TITLE='Wazi Code'`, `OPENCODE_RUNE_BUNDLE_ID='dev.wazi.code'`, `OPENCODE_RUNE_URL_SCHEME='wazi'`, `OPENCODE_RUNE_VERSION` (read from `apps/desktop/src/wazi_version.rs`) and `OPENCODE_RUNE_BUILD_CHANNEL=local`. It downloads the pinned OpenCode CLI 2.6.3 for the host architecture and writes the artifacts from `packaging/linux/package-wazi-linux.sh` into `target/Wazi-Code-Linux/`:

| Artifact | Use |
| --- | --- |
| `Wazi-Code-0.9.0-linux-<arch>.tar.zst` | Deterministic archive of `bin/` and `share/` (an XDG prefix for `~/.local`, or the contents of `/usr`). Extract under `~/.local` with `tar --zstd -xf ... -C ~/.local` and run `~/.local/bin/wazi-code`; the bundled CLI lands at `~/.local/share/opencode-rune/opencode-cli`. |
| `.deb` | Debian/Ubuntu: `sudo apt install ./Wazi-Code-0.9.0-linux-x64.deb` |
| `.rpm` | Fedora/openSUSE: `sudo dnf install ./Wazi-Code-0.9.0-linux-x64.rpm` |
| `.AppImage` | `chmod +x` and run; the pinned type2 runtime also supports `--appimage-extract-and-run`. |
| `SHA256SUMS` | `sha256sum --check SHA256SUMS` |

On Arch Linux the PKGBUILD in `packaging/arch/` installs the release tarball (desktop binary, bundled CLI, desktop entry, hicolor icons and licenses) under `/usr`:

```bash
cd packaging/arch
makepkg -si
```

The `.desktop` entry in the archive points at `/usr/bin/wazi-code`, so a `~/.local` extraction should be launched with `~/.local/bin/wazi-code` directly rather than through the desktop file. `wazi-code --version` prints `opencode-rune 0.9.0 (local)`.

The Egress router uses system tools on Linux: `warp-cli` from Cloudflare WARP (`cloudflare-warp-bin` on AUR, `cloudflare-warp` from Cloudflare's repository) for WARP, `tor` for Tor, `wireguard-tools` (`wg-quick`, `wg`) for WireGuard, `iproute2` (`ss`, `ip`) for port and route checks, and `polkit` (`pkexec`) or `sudo` for elevated restarts. On Linux the WARP daemon service is `warp-svc` (`sudo systemctl enable --now warp-svc`); WARP proxy preferences live in `~/.local/share/wazi-code/egress.json`. Reset usage stops only Wazi's private bundled engine (PID from its own `engine/state/opencode/service.json`, checked against the process image) and relaunches the app in its own process group. Linux packages ship no bundled browser engine because the browser-engine index has no `linux-x64` target; the browser pane reports itself unavailable.

GitHub Actions builds the same packages on `ubuntu-24.04` with Zig targeting glibc 2.31 (`.github/workflows/wazi-linux.yml`, job `package`, run by a `v*` tag or manually with the `package` input) and publishes `Wazi-Code-<version>-linux-x64.*` plus `SHA256SUMS` to the matching GitHub release.

## Changes in 0.3

The session browser uses a bundled, checksum-verified Chromium engine. See crates/browser-pane/src/source.rs and wazi/index.json. The local connector manager and stdio MCP server live in wazi/connect. Install Go 1.24.5 or newer for the Windows build. See wazi/START-HERE.txt for account setup, permissions and global registration. The portable build includes GitHub CLI and Go license notices. Native Windows navigation and live OAuth sign-ins still need testing.

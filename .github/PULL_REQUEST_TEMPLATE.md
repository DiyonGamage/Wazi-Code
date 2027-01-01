## Summary

<!-- What does this PR change, and why? -->

Closes #

## Area

- [ ] Wazi layer (Egress, DeepSeek jailbreak, session import, version identity)
- [ ] Desktop app / session view / code view / terminal / browser
- [ ] OpenCode engine, tools, plugins or feature crates
- [ ] Packaging, build scripts or Linux distribution
- [ ] Docs, README or assets

## How was it verified?

<!--
This repo verifies by building and running the app rather than adding automated tests.
List the commands you ran and what you saw:

- [ ] Built and ran the app (`Run-Wazi.cmd` / `Build-Wazi-Linux.sh` / `cargo run -p opencode-desktop -- --live`)
- [ ] `scripts/guardrails.sh` or `pwsh scripts/guardrails.ps1`
- [ ] `scripts/clippy.sh`
-->

## Screenshots / clip (UI changes)

<!-- Before and after, light and dark if relevant. -->

## Checklist

- [ ] Change is focused and scoped to one logical area
- [ ] No secrets, tokens, real session data or personal paths in the diff
- [ ] Docs / CHANGELOG updated when user-facing behavior or version changed
- [ ] Version bumped in `apps/desktop/src/wazi_version.rs` if this is a release change

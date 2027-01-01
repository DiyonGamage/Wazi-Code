# Linux v3.0.0 CLI crash fix (`createRequire` + Windows build path)

## Problem
The Linux `Wazi-Code-3.0.0` release bundles an `opencode-cli` binary that was compiled on Windows.
Bun inlines `__filename` as the build-machine source path for bundled CommonJS modules. In
`@effect/platform-node@4.1.0/dist/internal/http.js` that value is passed to `createRequire()`:

```js
const require = createRequire(typeof __filename === "string" ? __filename : import.meta.url);
```

On Linux this becomes a Windows path (for example `C:\Users\...\@effect\platform-node\dist\internal\http.js`),
so the backend exits with code 1:

```
TypeError: The argument 'filename' must be a file URL object, file URL string, or absolute path string.
```

The Electron/Desktop app then reports `Desktop IPC handler failed`.

## Fix
Patch `packages/cli/script/build.ts` (v3.0.0 source layout, from `Wazi-Code-3.0.0-source.zip`) to force
`createRequire(import.meta.url)` for `@effect/platform-node/dist/internal/http.js` during the Bun compile.
Inside a compiled Bun executable `import.meta.url` resolves to a valid embedded `file:///$bunfs/...` URL.

The patch also adds optional `BUN_COMPILE_EXECUTABLE` support so builds can use a local checksum-verified
Bun baseline runtime.

## How to apply (against `Wazi-Code-3.0.0-source.zip`)

```bash
unzip Wazi-Code-3.0.0-source.zip
cd Wazi-Code-3.0.0-source
patch -p1 < /path/to/docs/archive/v3.0.0/v3.0.0-linux-cli-createRequire.patch
# then build the CLI for linux-x64-baseline with OPENCODE_CHANNEL=prod OPENCODE_VERSION=3.0.0
```

After rebuilding, replace `resources/opencode-cli` in the Linux package and clear the staged copy
(`~/.config/ai.wazicode.desktop/cli/3.0.0-x64/opencode-cli`) so the desktop app re-stages the fixed binary.

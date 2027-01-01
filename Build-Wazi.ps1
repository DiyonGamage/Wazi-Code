# Build the native x64 Windows client and stage a matching OpenCode v2 server.
[CmdletBinding()]
param([switch]$Optimized, [string]$CliFile)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if ($env:OS -ne 'Windows_NT') { throw 'Run this script on Windows x64.' }
$root = $PSScriptRoot
Push-Location $root
try {
    $env:OPENCODE_RUNE_EMBED_PLUGINS = '1'
    $env:OPENCODE_RUNE_WINDOW_TITLE = 'Wazi Code'
    $env:OPENCODE_RUNE_BUNDLE_ID = 'dev.wazi.code'
    $env:OPENCODE_RUNE_URL_SCHEME = 'wazi'
    $env:OPENCODE_RUNE_VERSION = '4.0.0'
    if (-not $env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = Join-Path $root 'target' }
    $target = 'x86_64-pc-windows-msvc'
    $profile = if ($Optimized) { 'release-quick' } else { 'dev-fast' }
    $out = Join-Path $root 'target/Wazi Code'
    New-Item -ItemType Directory -Path $out -Force | Out-Null
    $cli = Join-Path $out 'opencode-cli.exe'
    if ($CliFile) {
        if ((Resolve-Path $CliFile).Path -ne $cli) { Copy-Item -LiteralPath $CliFile -Destination $cli }
    } elseif (!(Test-Path $cli)) {
        node scripts/fetch-cli.mjs --target windows-x64 --dest $out --version 2.6.3
        if ($LASTEXITCODE) { throw 'Could not download the pinned OpenCode CLI. Use -CliFile with the portable copy.' }
    }
    if ((Get-FileHash $cli -Algorithm SHA256).Hash -ne 'fa835dbab886b31ae05fd706e1a603131024d3a7c8abd9ab9ab0330074506080') {
        throw 'The CLI does not match the pinned Windows x64 baseline package.'
    }
    Set-Content -LiteralPath (Join-Path $out 'opencode-cli.version') -Encoding ascii -Value '2.6.3'
    $compileArgs = @('build','--locked','--target',$target,'-p','opencode-desktop','--profile',$profile,'--no-default-features')
    if ($Optimized) {
        $compileArgs += @('--config','profile.release-quick.opt-level=2','--config','profile.release-quick.codegen-units=64')
    }
    cargo @compileArgs
    if ($LASTEXITCODE) { throw 'Cargo build failed. Check the first error above.' }
    Copy-Item (Join-Path $env:CARGO_TARGET_DIR "$target/$profile/opencode-desktop.exe") "$out/Wazi Code.exe"
    foreach ($file in @('LICENSE','THIRD_PARTY_NOTICES.md','Install.bat','wazi/START-HERE.txt','wazi/Install-Wazi.ps1','wazi/OpenCode-CLI-LICENSE.txt')) {
        Copy-Item $file $out
    }
    Copy-Item 'wazi/skills/LICENSE' "$out/Superpowers-LICENSE.txt"
    if (!(Test-Path "$out/Wazi.profile.md")) { Copy-Item 'wazi/Wazi.profile.md' $out }
    Push-Location 'wazi/connect'
    try {
        go build -trimpath -ldflags="-H windowsgui -s -w" -o "$out/Wazi Connect.exe" .
        if ($LASTEXITCODE) { throw 'Install Go 1.24.5 or newer and rebuild.' }
    } finally { Pop-Location }
    foreach ($name in @('GitHub-CLI-LICENSE.txt','Go-LICENSE.txt')) { Copy-Item "wazi/$name" $out }
    $browser = Join-Path $out 'Browser'
    New-Item -ItemType Directory -Force -Path $browser | Out-Null
    Copy-Item 'wazi/index.json' $browser
    $sha = '9740af60994bc837d44d85633caedbd0561598cd2e688b31bdc5a34cf5caf254'
    $bundle = Join-Path $browser 'engine.tar.zst'
    if (!(Test-Path $bundle)) {
        $bundleTmp = "$bundle.tmp"
        Remove-Item -LiteralPath $bundleTmp -Force -ErrorAction SilentlyContinue
        try {
            Invoke-WebRequest -UseBasicParsing "https://anoma.ly/release/opencode-rune/files/$sha/OpenCode-Browser-Engine-158.0.7.58-windows-x64.tar.zst" -OutFile $bundleTmp
            if ((Get-FileHash $bundleTmp -Algorithm SHA256).Hash -ne $sha) { throw 'Invalid browser archive hash.' }
            Move-Item -LiteralPath $bundleTmp -Destination $bundle -Force
        } finally {
            Remove-Item -LiteralPath $bundleTmp -Force -ErrorAction SilentlyContinue
        }
    }
    if ((Get-FileHash $bundle -Algorithm SHA256).Hash -ne $sha) {
        Remove-Item -LiteralPath $bundle -Force -ErrorAction SilentlyContinue
        throw 'Invalid browser archive hash.'
    }
    $ghzip = Join-Path $root 'target/gh.zip'
    $ghSha = 'fbf16c540c4c167fd0b55da15e52cd62ee47a36bdb54e3092583699eff301ef7'
    if (!(Test-Path $ghzip)) {
        $ghTmp = "$ghzip.tmp"
        Remove-Item -LiteralPath $ghTmp -Force -ErrorAction SilentlyContinue
        try {
            Invoke-WebRequest -UseBasicParsing 'https://github.com/cli/cli/releases/download/v2.108.0/gh_2.108.0_windows_amd64.zip' -OutFile $ghTmp
            if ((Get-FileHash $ghTmp -Algorithm SHA256).Hash -ne $ghSha) { throw 'Invalid GitHub CLI archive hash.' }
            Move-Item -LiteralPath $ghTmp -Destination $ghzip -Force
        } finally {
            Remove-Item -LiteralPath $ghTmp -Force -ErrorAction SilentlyContinue
        }
    }
    if ((Get-FileHash $ghzip -Algorithm SHA256).Hash -ne $ghSha) {
        Remove-Item -LiteralPath $ghzip -Force -ErrorAction SilentlyContinue
        throw 'Invalid GitHub CLI archive hash.'
    }
    Expand-Archive -LiteralPath $ghzip -DestinationPath 'target/gh' -Force
    Copy-Item 'target/gh/bin/gh.exe' $out
    Write-Host "Ready in $out"
} finally { Pop-Location }


# Per-user installation: copies the portable app to %LOCALAPPDATA%\Programs\Wazi Code,
# creates Start menu and Desktop shortcuts, and optionally launches it.
# No administrator rights and no development tools are required.
[CmdletBinding()]
param([switch]$Launch)
$ErrorActionPreference = 'Stop'
$dst = Join-Path $env:LOCALAPPDATA 'Programs/Wazi Code'
$exe = Join-Path $dst 'Wazi Code.exe'
$files = @('Wazi Code.exe','Wazi Connect.exe','gh.exe','GitHub-CLI-LICENSE.txt','Go-LICENSE.txt','opencode-cli.exe','opencode-cli.version','LICENSE','THIRD_PARTY_NOTICES.md','START-HERE.txt','Superpowers-LICENSE.txt','OpenCode-CLI-LICENSE.txt','Wazi.profile.md','Browser/index.json','Browser/engine.tar.zst')
foreach ($file in $files) {
    if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot $file) -PathType Leaf)) { throw "Missing $file. Extract the whole ZIP first." }
}
if (Get-Process -Name 'Wazi Code' -ErrorAction SilentlyContinue) {
    throw 'Wazi Code is currently running. Close it first, then run Install.bat again.'
}
# Remove Windows "downloaded from the internet" marks so the installed unsigned
# app does not trigger SmartScreen. (A code-signing certificate is the permanent
# fix; this only clears the download mark on files you already chose to run.)
Get-ChildItem -LiteralPath $PSScriptRoot -Recurse -File -ErrorAction SilentlyContinue | Unblock-File -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $dst | Out-Null
foreach ($file in $files) {
    $to = Join-Path $dst $file
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $to) | Out-Null
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $to -Force
}
function New-WaziShortcut([string]$Path) {
    $link = (New-Object -ComObject WScript.Shell).CreateShortcut($Path)
    $link.TargetPath = $exe
    $link.WorkingDirectory = $dst
    $link.IconLocation = "$exe,0"
    $link.Save()
}
New-WaziShortcut (Join-Path ([Environment]::GetFolderPath('Programs')) 'Wazi Code.lnk')
New-WaziShortcut (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Wazi Code.lnk')
Write-Host "Installed Wazi Code at $dst. Open it from Start or your Desktop."
if ($Launch) {
    Start-Process -FilePath $exe -WorkingDirectory $dst
}

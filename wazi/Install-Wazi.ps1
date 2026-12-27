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
$dstPrefix = [System.IO.Path]::GetFullPath($dst).TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
$running = Get-Process -Name 'Wazi Code','Wazi Connect','opencode-cli' -ErrorAction SilentlyContinue | Where-Object {
    try {
        $_.Path -and [System.IO.Path]::GetFullPath($_.Path).StartsWith($dstPrefix, [System.StringComparison]::OrdinalIgnoreCase)
    } catch {
        $false
    }
}
if ($running) {
    $names = ($running.ProcessName | Select-Object -Unique) -join ', '
    throw "Wazi Code ($names) is currently running. Close it first, then run Install.bat again."
}
New-Item -ItemType Directory -Force -Path $dst | Out-Null
# Remove Windows "downloaded from the internet" marks only on the explicit Wazi Code
# files being installed — never recursively on unrelated files in the source folder.
foreach ($file in $files) {
    $from = Join-Path $PSScriptRoot $file
    $to = Join-Path $dst $file
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $to) | Out-Null
    Copy-Item -LiteralPath $from -Destination $to -Force
    Unblock-File -LiteralPath $to -ErrorAction SilentlyContinue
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

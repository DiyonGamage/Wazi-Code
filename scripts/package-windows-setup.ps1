param(
  [Parameter(Mandatory = $true)][string]$SourceDir,
  [string]$OutFile = "",
  [string]$FriendlyName = "Wazi Code 4.0.0 Setup"
)

$ErrorActionPreference = "Stop"
$src = (Resolve-Path -LiteralPath $SourceDir).Path
if (-not $OutFile) {
  $OutFile = Join-Path (Split-Path -Parent $src) "Wazi-Code-4.0.0-windows-x64-setup.exe"
}
$out = [System.IO.Path]::GetFullPath($OutFile)
$iexpress = Join-Path $env:WINDIR "system32\iexpress.exe"
if (-not (Test-Path -LiteralPath $iexpress)) { throw "IExpress not found: $iexpress" }

$required = @("Wazi Code.exe", "opencode-cli.exe", "Install-Wazi.ps1", "Install.bat")
foreach ($name in $required) {
  if (-not (Test-Path -LiteralPath (Join-Path $src $name) -PathType Leaf)) {
    throw "Missing required file in source dir: $name"
  }
}

$stage = Join-Path $env:TEMP ("wazi-setup-stage-" + [guid]::NewGuid().ToString("N"))
$sed = Join-Path $env:TEMP ("wazi-setup-" + [guid]::NewGuid().ToString("N") + ".sed")
New-Item -ItemType Directory -Force -Path $stage | Out-Null
try {
  Get-ChildItem -LiteralPath $src -Force | Where-Object { $_.Name -notmatch '\.bak$' } | ForEach-Object {
    Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $stage $_.Name) -Recurse -Force
  }

  $files = Get-ChildItem -LiteralPath $stage -File | Select-Object -ExpandProperty Name
  $strings = @()
  $src0 = @()
  for ($i = 0; $i -lt $files.Count; $i++) {
    $strings += "FILE$i=`"$($files[$i])`""
    $src0 += "%FILE$i%="
  }

  $content = @"
[Version]
Class=IEXPRESS
SEDVersion=3
[Options]
PackagePurpose=InstallApp
ShowInstallProgramWindow=1
HideExtractAnimation=0
UseLongFileName=1
InsideCompressed=0
CAB_FixedSize=0
CAB_ResvCodeSigning=0
RebootMode=N
InstallPrompt=
DisplayLicense=
FinishMessage=
TargetName=$out
FriendlyName=$FriendlyName
AppLaunched=cmd.exe /d /c Install.bat
PostInstallCmd=<None>
AdminQuietInstCmd=
UserQuietInstCmd=
SourceFiles=SourceFiles
[Strings]
InstallPrompt=
DisplayLicense=
FinishMessage=
TargetName=$out
FriendlyName=$FriendlyName
AppLaunched=cmd.exe /d /c Install.bat
PostInstallCmd=<None>
AdminQuietInstCmd=
UserQuietInstCmd=
$($strings -join "`r`n")
[SourceFiles]
SourceFiles0=$stage\
[SourceFiles0]
$($src0 -join "`r`n")
"@
  [System.IO.File]::WriteAllText($sed, $content, [System.Text.Encoding]::ASCII)

  if (Test-Path -LiteralPath $out) { Remove-Item -Force -LiteralPath $out }
  $p = Start-Process -FilePath $iexpress -ArgumentList @("/N", "/Q", $sed) -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw "IExpress failed with exit code $($p.ExitCode)" }
  if (-not (Test-Path -LiteralPath $out)) { throw "IExpress did not produce: $out" }
  Get-Item -LiteralPath $out | Select-Object FullName, Length, LastWriteTime
}
finally {
  Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $sed -Force -ErrorAction SilentlyContinue
}
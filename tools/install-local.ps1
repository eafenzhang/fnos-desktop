# Install the release build into %LOCALAPPDATA%\fnOS (same layout as the NSIS package)
# and create Start Menu / Desktop shortcuts.
#
# Why this exists (2026-12-10): during development it is tempting to run
# target\release\fnos-desktop.exe in place. If the repo directory carries a
# Low integrity label (this machine's "DS Bot" directory does), Windows forces the
# process down to Low IL and tray icon registration is refused. Installing under
# %LOCALAPPDATA%\fnOS matches a real install and makes behaviour reproducible.
#
# Usage (from the repo root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools\install-local.ps1
#   powershell ... -File tools\install-local.ps1 -Uninstall    # remove shortcuts only
#
# Idempotent: re-running overwrites the binaries and recreates the shortcuts.
#
# NOTE: keep this file ASCII-only and LF-terminated. PowerShell 5 parses a BOM-less
# UTF-8 script as ANSI, so non-ASCII text here would be mangled; the repo's
# line-ending gate also forbids CRLF.

param(
  [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$release = Join-Path $root 'src-tauri\target\release'
$assets = Join-Path $root 'src-tauri\assets\fnos-mods'
$installDir = Join-Path $env:LOCALAPPDATA 'fnOS'
$exe = Join-Path $installDir 'fnos-desktop.exe'

$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
$desktop = [Environment]::GetFolderPath('Desktop')
$lnkStart = Join-Path $startMenu 'fnOS.lnk'
$lnkDesktop = Join-Path $desktop 'fnOS.lnk'

function Remove-Shortcuts {
  foreach ($p in @($lnkStart, $lnkDesktop)) {
    if (Test-Path $p) { Remove-Item $p -Force; Write-Host "removed $p" }
  }
}

if ($Uninstall) {
  Remove-Shortcuts
  Write-Host ''
  Write-Host "Shortcuts removed. Program directory kept: $installDir"
  Write-Host "To remove everything, delete that directory and $env:APPDATA\com.fnos.desktop manually."
  exit 0
}

if (-not (Test-Path (Join-Path $release 'fnos-desktop.exe'))) {
  throw "Missing build output: $release\fnos-desktop.exe (run cargo build --release first)"
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null

# Binaries: the exe plus WebView2Loader.dll (required next to the exe).
Copy-Item (Join-Path $release 'fnos-desktop.exe') $installDir -Force
$loader = Join-Path $release 'WebView2Loader.dll'
if (Test-Path $loader) { Copy-Item $loader $installDir -Force }

# Compliance files: the About page reads LICENSE/NOTICE from resource_dir(),
# which on Windows is the directory holding the executable.
$modsDst = Join-Path $installDir 'fnos-mods'
if (Test-Path $assets) {
  if (Test-Path $modsDst) { Remove-Item $modsDst -Recurse -Force }
  Copy-Item $assets $modsDst -Recurse -Force
}

# Shortcuts (icon comes from the exe itself).
$shell = New-Object -ComObject WScript.Shell
foreach ($lnk in @($lnkStart, $lnkDesktop)) {
  $s = $shell.CreateShortcut($lnk)
  $s.TargetPath = $exe
  $s.WorkingDirectory = $installDir
  $s.Description = 'fnOS desktop shell'
  $s.IconLocation = "$exe,0"
  $s.Save()
  Write-Host "created $lnk"
}
[Runtime.InteropServices.Marshal]::ReleaseComObject($shell) | Out-Null

Write-Host ''
Write-Host "Installed to: $installDir"
Write-Host 'Launch it from the desktop or Start Menu shortcut.'
Write-Host ''
Write-Host 'Tray self-check (--tray-only: exit 0 = OK, 4 = unavailable):'
Write-Host "  & '$exe' --tray-only; `$LASTEXITCODE"

# Nerve Installer
# Copies the release binary + HTML to AppData and creates Start Menu,
# Desktop, and Startup shortcuts.
#
# Safe to re-run: it overwrites in place and reuses the same shortcut names,
# so repeated installs never leave duplicates behind.
#
# Non-interactive by default. Pass -Launch to start Nerve when it finishes.

param(
    [switch]$Launch,
    [switch]$NoStartup,
    [switch]$NoDesktop
)

$ErrorActionPreference = "Stop"

$installDir = "$env:LOCALAPPDATA\ClipSync"
$startMenu  = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs"
$startupDir = "$startMenu\Startup"
$desktopDir = [Environment]::GetFolderPath([Environment+SpecialFolder]::DesktopDirectory)
$exeName    = "nerve.exe"
# Resolved against the script's own folder rather than the caller's working
# directory, so the install works no matter where it is invoked from.
$source     = Join-Path $PSScriptRoot "target\release\$exeName"

Write-Host "Installing Nerve..." -ForegroundColor Cyan

if (-not (Test-Path $source)) {
    throw "Release binary not found at '$source'. Run 'cargo build --release' first."
}

# Nerve holds a single-instance lock and keeps its exe open while running.
# Stop it before copying, or the overwrite fails with a sharing violation.
$running = Get-Process nerve -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "  Stopping running instance..." -ForegroundColor Gray
    $running | Stop-Process -Force
    Start-Sleep -Seconds 1
}

# Nerve starts its bundled search backend as a child process. The backend can
# outlive the UI process, leaving tpsearch.exe locked during an update. Stop
# only the copy from this install directory; never touch another tpsearch.
$installedTpsearch = Join-Path $installDir "tpsearch.exe"
$searchProcesses = Get-Process tpsearch -ErrorAction SilentlyContinue | Where-Object {
    try { $_.Path -eq $installedTpsearch } catch { $false }
}
if ($searchProcesses) {
    Write-Host "  Stopping installed search backend..." -ForegroundColor Gray
    $searchProcesses | Stop-Process -Force
    Start-Sleep -Milliseconds 500
}

New-Item -ItemType Directory -Force -Path "$installDir\html" | Out-Null
New-Item -ItemType Directory -Force -Path "$installDir\mission-control" | Out-Null
Copy-Item $source "$installDir\$exeName" -Force
Copy-Item (Join-Path $PSScriptRoot "html\*") "$installDir\html\" -Force -Recurse
Copy-Item (Join-Path $PSScriptRoot "mission-control\*") "$installDir\mission-control\" -Force -Recurse
# Search panel backend: tpsearch.exe from the sibling Rust-Search- repo.
$tpsearch = Join-Path $PSScriptRoot "..\..\Rust-Search-\target\release\tpsearch.exe"
if (Test-Path $tpsearch) {
    Copy-Item $tpsearch "$installDir\tpsearch.exe" -Force
} else {
    Write-Host "  tpsearch.exe not built (cargo build --release in Rust-Search-); search panel will use PATH" -ForegroundColor Yellow
}
$iconSource = Join-Path $PSScriptRoot "assets\nerve.ico"
if (Test-Path $iconSource) {
    Copy-Item $iconSource "$installDir\nerve.ico" -Force
}

Write-Host "  Installed to: $installDir" -ForegroundColor Green

# --- Shortcuts ------------------------------------------------------------
# One name, "Nerve", used everywhere. An older build installed a
# "ClipSync Agent" startup shortcut; remove it so the two do not both fire.
$legacy = "$startupDir\ClipSync Agent.lnk"
if (Test-Path $legacy) {
    Remove-Item $legacy -Force
    Write-Host "  Removed legacy startup shortcut" -ForegroundColor Gray
}

$shell = New-Object -ComObject WScript.Shell

function New-NerveShortcut {
    param([string]$Path, [string]$Label)
    $sc = $shell.CreateShortcut($Path)
    $sc.TargetPath = "$installDir\$exeName"
    $sc.WorkingDirectory = $installDir
    $sc.Description = "Nerve - selection capture, clipboard, canon workbench"
    $shortcutIcon = "$installDir\nerve.ico"
    $sc.IconLocation = if (Test-Path $shortcutIcon) { "$shortcutIcon,0" } else { "$installDir\$exeName,0" }
    $sc.Save()
    Write-Host "  $Label" -ForegroundColor Green
}

New-NerveShortcut "$startMenu\Nerve.lnk" "Start Menu entry"

if (-not $NoDesktop) {
    if ($desktopDir -and (Test-Path -LiteralPath $desktopDir)) {
        New-NerveShortcut (Join-Path $desktopDir "Nerve.lnk") "Desktop shortcut"
    } else {
        Write-Host "  Windows Desktop folder is unavailable; skipped Desktop shortcut" -ForegroundColor Yellow
    }
}

if (-not $NoStartup) {
    New-NerveShortcut "$startupDir\Nerve.lnk" "Starts automatically at login"
}

Write-Host ""
Write-Host "Nerve installed." -ForegroundColor Cyan
Write-Host "Config: $env:APPDATA\clipsync-agent\config.json" -ForegroundColor Gray
Write-Host ""
Write-Host "Hotkeys:" -ForegroundColor Gray
Write-Host "  Ctrl+Alt+J  selection toolbar     Ctrl+Alt+Q  claim capsule" -ForegroundColor DarkGray
Write-Host "  Ctrl+Shift+V Stratum actions      Ctrl+Alt+U  canon workbench" -ForegroundColor DarkGray
Write-Host "  Ctrl+Alt+B  atom builder          Ctrl+Alt+N  reconciliation" -ForegroundColor DarkGray
Write-Host "  Ctrl+Alt+S  shortcuts studio      Ctrl+Alt+M  mission control" -ForegroundColor DarkGray

if ($Launch) {
    Start-Process "$installDir\$exeName" -WorkingDirectory $installDir
    Write-Host ""
    Write-Host "Launched. Look for the tray icon." -ForegroundColor Cyan
}

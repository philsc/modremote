# Installs modremote for the current Windows user:
#   - copies modremote.exe to %LOCALAPPDATA%\modremote
#   - starts it now, and at every logon through a Startup shortcut
#   - lets it through Windows Firewall on private networks (asks for
#     administrator rights once)
#
# Run from the folder with the exe:
#   powershell -ExecutionPolicy Bypass -File install.ps1 [-GameDir "D:\SteamLibrary\steamapps\common\Enshrouded"] [-Port 8787]
param(
    [string]$Exe = (Join-Path $PSScriptRoot "modremote.exe"),
    [string]$GameDir = "",
    [int]$Port = 8787
)
$ErrorActionPreference = "Stop"

if (-not (Test-Path $Exe)) { throw "There is no $Exe. Put install.ps1 next to modremote.exe." }
if ($GameDir) {
    # The program starts in its own folder, so a relative path must become
    # an absolute one. A trailing backslash would escape the closing quote
    # of --game-dir "...".
    $GameDir = (Resolve-Path -LiteralPath $GameDir).Path.TrimEnd('\')
}

$dir = Join-Path $env:LOCALAPPDATA "modremote"
$target = Join-Path $dir "modremote.exe"
New-Item -ItemType Directory -Force -Path $dir | Out-Null

# Stop a running copy so the exe can be replaced.
Get-Process -Name "modremote" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 500
Copy-Item -Force $Exe $target

$arguments = "--listen 0.0.0.0:$Port"
if ($GameDir) { $arguments += " --game-dir `"$GameDir`"" }

$startup = [Environment]::GetFolderPath("Startup")
$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut((Join-Path $startup "Mod Remote.lnk"))
$link.TargetPath = $target
$link.Arguments = $arguments
$link.WorkingDirectory = $dir
$link.Description = "Manage game mods from your phone"
$link.Save()

# The rule allows the program rather than a port, so it stays right when
# the script runs again with another -Port.
$rule = "Mod Remote web page"
if (-not (Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue)) {
    Write-Host "Letting Mod Remote through the firewall on private networks (needs administrator rights)..."
    $program = $target -replace "'", "''"
    $cmd = "New-NetFirewallRule -DisplayName '$rule' -Direction Inbound -Action Allow -Protocol TCP -Profile Private -Program '$program'"
    try {
        Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-Command", $cmd
    } catch {
        Write-Warning "The firewall rule wasn't added, so the phone may not reach the PC. Run install.ps1 again to retry."
    }
}

Start-Process -FilePath $target -ArgumentList $arguments -WorkingDirectory $dir
Write-Host "Installed to $target and started it. It starts again at every logon."
Write-Host "A browser opens on this PC to choose a PIN the first time."
Write-Host "Log: $env:APPDATA\modremote\server.log"
Write-Host "Your Wi-Fi network must be set to Private in Windows for the phone to reach it."

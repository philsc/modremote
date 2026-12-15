# Removes what install.ps1 set up. The PIN and log in
# %APPDATA%\modremote are kept; delete that folder too to forget them.
$ErrorActionPreference = "Continue"
Get-Process -Name "modremote" -ErrorAction SilentlyContinue | Stop-Process -Force
Remove-Item -Force (Join-Path ([Environment]::GetFolderPath("Startup")) "Mod Remote.lnk") -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 500
Remove-Item -Recurse -Force (Join-Path $env:LOCALAPPDATA "modremote") -ErrorAction SilentlyContinue
$rule = "Mod Remote web page"
if (Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue) {
    Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-Command", "Remove-NetFirewallRule -DisplayName '$rule'"
}
Write-Host "Uninstalled."

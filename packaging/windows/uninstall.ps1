# Removes what install.ps1 set up. The PIN and log in
# %APPDATA%\modremote are kept; delete that folder too to forget them.
$ErrorActionPreference = "Continue"
$dir = Join-Path $env:LOCALAPPDATA "modremote"
$target = Join-Path $dir "modremote.exe"
# Stop this user's copy, and wait until Windows lets go of the exe so that
# its folder can be removed.
$running = Get-Process -Name "modremote" -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $target }
if ($running) {
    $running | Stop-Process -Force
    $running | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
}
Remove-Item -Force (Join-Path ([Environment]::GetFolderPath("Startup")) "Mod Remote.lnk") -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
$rule = "Mod Remote web page ($env:USERNAME)"
if (Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue) {
    $name = $rule -replace "'", "''"
    Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-Command", "Remove-NetFirewallRule -DisplayName '$name'"
}
Write-Host "Uninstalled."

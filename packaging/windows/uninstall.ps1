# Removes what install.ps1 set up. The PIN and log in
# %APPDATA%\modremote are kept; delete that folder too to forget them.
$ErrorActionPreference = "Continue"
$dir = Join-Path $env:LOCALAPPDATA "modremote"
# Stop this user's copies, wherever they run from, and wait until Windows
# lets go of the exe so that its folder can be removed.
$session = (Get-Process -Id $PID).SessionId
$running = Get-Process -Name "modremote" -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }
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
    # Declining the prompt only prints an error, so look for the rule again.
    if (Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue) {
        Write-Warning "The firewall rule `"$rule`" is still there. Run uninstall.ps1 again to remove it."
        Write-Host "Uninstalled, except for the firewall rule."
        exit 1
    }
}
Write-Host "Uninstalled."

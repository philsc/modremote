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
# The logon task, and the Startup shortcut of an older install.
Unregister-ScheduledTask -TaskName "Mod Remote ($env:USERNAME)" -TaskPath "\" -Confirm:$false -ErrorAction SilentlyContinue
Remove-Item -Force -LiteralPath (Join-Path ([Environment]::GetFolderPath("Startup")) "Mod Remote.lnk") -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force -LiteralPath $dir -ErrorAction SilentlyContinue
# What couldn't be removed.
$left = @()
# E.g. the exe is still in use, or a virus scan holds it.
if (Test-Path -LiteralPath $dir) {
    Write-Warning "Couldn't remove $dir. Close Mod Remote and run uninstall.ps1 again."
    $left += "the program's folder"
}
$rule = "Mod Remote web page ($env:USERNAME)"
$target = Join-Path $dir "modremote.exe"
# install.ps1's rule, and any other for the program, such as the Block
# rules Windows adds when its firewall prompt is cancelled.
function Test-FirewallRules {
    [bool](Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue) -or
        [bool](Get-NetFirewallApplicationFilter | Where-Object { $_.Program -eq $target })
}
if (Test-FirewallRules) {
    $name = $rule -replace "'", "''"
    $program = $target -replace "'", "''"
    $cmd = "Remove-NetFirewallRule -DisplayName '$name' -ErrorAction SilentlyContinue; " +
        "Get-NetFirewallApplicationFilter | Where-Object { `$_.Program -eq '$program' } | Get-NetFirewallRule | Remove-NetFirewallRule"
    # Already elevated (e.g. over ssh as an administrator): run it here.
    $identity = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        if ($identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            & ([scriptblock]::Create($cmd))
        } else {
            Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-Command", $cmd
        }
    } catch { }
    # Declining the prompt only prints an error, so look for the rules again.
    if (Test-FirewallRules) {
        Write-Warning "Firewall rules for Mod Remote are still there. Run uninstall.ps1 again to remove them."
        $left += "the firewall rules"
    }
}
if ($left) {
    Write-Host "Uninstalled, except for $($left -join ' and ')."
    exit 1
}
Write-Host "Uninstalled."

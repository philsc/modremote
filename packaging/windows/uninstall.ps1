# Removes what install.ps1 set up. The PIN and log in
# %APPDATA%\modremote are kept; delete that folder too to forget them.
$ErrorActionPreference = "Continue"
$dir = Join-Path $env:LOCALAPPDATA "modremote"
# Keyed on the user as Windows knows them, as in install.ps1, not on the
# USERNAME variable, which depends on how the session was started.
$me = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$userName = $me.Split('\')[-1]
$taskName = "Mod Remote ($userName)"
# Stop this user's copies, wherever they run from, and the task's run, and
# wait until Windows lets go of the exe so that its folder can be removed.
# Found by owner, not by session: over ssh the script runs apart from the
# desktop where the logon task started the program. GetOwner fails for a
# copy that exited after it was listed, which is fine. They're listed
# before the task's run is stopped, so that its copy, which is exiting
# then, is still waited for.
$running = @(Get-CimInstance Win32_Process -Filter "Name='modremote.exe'" | Where-Object {
    $owner = Invoke-CimMethod -InputObject $_ -MethodName GetOwner -ErrorAction SilentlyContinue
    $owner -and $owner.ReturnValue -eq 0 -and "$($owner.Domain)\$($owner.User)" -eq $me
} | ForEach-Object { $_.ProcessId })
Stop-ScheduledTask -TaskName $taskName -TaskPath "\" -ErrorAction SilentlyContinue
if ($running) {
    Stop-Process -Id $running -Force -ErrorAction SilentlyContinue
    Wait-Process -Id $running -Timeout 10 -ErrorAction SilentlyContinue
}
# The logon task, and the Startup shortcut of an older install.
Unregister-ScheduledTask -TaskName $taskName -TaskPath "\" -Confirm:$false -ErrorAction SilentlyContinue
Remove-Item -Force -LiteralPath (Join-Path ([Environment]::GetFolderPath("Startup")) "Mod Remote.lnk") -ErrorAction SilentlyContinue
Remove-Item -Recurse -Force -LiteralPath $dir -ErrorAction SilentlyContinue
# What couldn't be removed.
$left = @()
# E.g. the exe is still in use, or a virus scan holds it.
if (Test-Path -LiteralPath $dir) {
    Write-Warning "Couldn't remove $dir. Close Mod Remote and run uninstall.ps1 again."
    $left += "the program's folder"
}
$rule = "Mod Remote web page ($userName)"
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

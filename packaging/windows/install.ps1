# Installs modremote for the current Windows user:
#   - copies modremote.exe to %LOCALAPPDATA%\modremote
#   - starts it now, and at every logon through a scheduled task of the
#     user's own (not the Startup folder, which only Explorer runs, so a
#     replacement shell such as Steam's Big Picture never would)
#   - lets it through Windows Firewall from the local network, on private
#     networks only (asks for administrator rights once)
#
# Run from the folder with the exe:
#   powershell -ExecutionPolicy Bypass -File install.ps1 [-GameDir "D:\SteamLibrary\steamapps\common\Enshrouded"] [-Port 8787]
# Running it again (e.g. to update) keeps the -GameDir and -Port of the
# last run unless they are given again. -FindGame goes back to finding the
# game through Steam. (-GameDir "" can't do that: Windows PowerShell leaves
# an empty argument out when it starts another program, here powershell.)
#
# -NoAutostart is for a PC where something else starts the program, e.g. an
# updater that runs at logon and starts it with options of its own: the
# program is copied, unblocked and let through the firewall, the logon task
# or Startup shortcut of an earlier install is removed, and nothing is
# registered or started. -GameDir, -FindGame and -Port do nothing then.
param(
    [string]$Exe = (Join-Path $PSScriptRoot "modremote.exe"),
    [string]$GameDir = "",
    [switch]$FindGame,
    [int]$Port = 8787,
    [switch]$NoAutostart
)
$ErrorActionPreference = "Stop"

if ($FindGame -and $GameDir) { throw "Give either -GameDir or -FindGame, not both." }

if (-not (Test-Path -LiteralPath $Exe)) { throw "There is no $Exe. Put install.ps1 next to modremote.exe." }

# This user, as Windows knows them. (The USERDOMAIN and USERNAME variables
# depend on how the session was started, e.g. over ssh.) The task, the
# firewall rule and the copies to stop are all keyed on it, so that a run
# over ssh finds what a local run made, and the other way round.
$me = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$userName = $me.Split('\')[-1]

# The last run's options, from the logon task it made, or from the Startup
# shortcut that installs before the task made.
$taskName = "Mod Remote ($userName)"
$task = Get-ScheduledTask -TaskName $taskName -TaskPath "\" -ErrorAction SilentlyContinue
$linkPath = Join-Path ([Environment]::GetFolderPath("Startup")) "Mod Remote.lnk"
$previous = ""
if ($task) {
    $previous = [string]$task.Actions[0].Arguments
} elseif (Test-Path -LiteralPath $linkPath) {
    $previous = (New-Object -ComObject WScript.Shell).CreateShortcut($linkPath).Arguments
}
if (-not $PSBoundParameters.ContainsKey("Port") -and $previous -match '--listen \S+:(\d+)') {
    $Port = [int]$Matches[1]
}
$gameArg = ""
if ($NoAutostart) {
    # Nothing is started with them, so a -GameDir that doesn't exist
    # mustn't stop the install.
} elseif ($GameDir) {
    # The program starts in its own folder, so a relative path must become
    # an absolute one. A trailing backslash (as in D:\) would escape the
    # closing quote of --game-dir "...", so it's doubled: "D:\\" reaches the
    # program as D:\.
    $GameDir = (Resolve-Path -LiteralPath $GameDir).ProviderPath
    if ($GameDir.EndsWith('\')) { $GameDir += '\' }
    $gameArg = " --game-dir `"$GameDir`""
} elseif (-not $FindGame -and $previous -match ' --game-dir ".*"') {
    # Already resolved and quoted by the run that wrote it.
    $gameArg = $Matches[0]
}

$dir = Join-Path $env:LOCALAPPDATA "modremote"
$target = Join-Path $dir "modremote.exe"
New-Item -ItemType Directory -Force -Path $dir | Out-Null

# This user's running copies, from anywhere (e.g. one double-clicked in
# Downloads, which would keep the port). Found by owner, not by session:
# over ssh the script runs in a session of its own, apart from the desktop
# where the logon task started the program. Other users' copies are left
# alone; GetOwner fails for them without administrator rights anyway.
# GetOwner also fails for a copy that exited after it was listed (e.g.
# while the task's run is stopped, or when it can't get the port), which
# mustn't stop the script.
function Get-OwnCopies {
    @(Get-CimInstance Win32_Process -Filter "Name='modremote.exe'" | Where-Object {
        $owner = Invoke-CimMethod -InputObject $_ -MethodName GetOwner -ErrorAction SilentlyContinue
        $owner -and $owner.ReturnValue -eq 0 -and "$($owner.Domain)\$($owner.User)" -eq $me
    })
}
# Stop them, and the task's run (so that starting the task again below
# isn't ignored as a second instance), and wait until Windows lets go of
# the exe, so that it can be replaced. They're listed before the task's run
# is stopped: listed after, its copy may already be exiting, GetOwner fails
# for it, and it isn't waited for, so the exe may still be in use below.
$running = @(Get-OwnCopies | ForEach-Object { $_.ProcessId })
if ($task) { Stop-ScheduledTask -TaskName $taskName -TaskPath "\" -ErrorAction SilentlyContinue }
if ($running) {
    Stop-Process -Id $running -Force -ErrorAction SilentlyContinue
    Wait-Process -Id $running -Timeout 10 -ErrorAction SilentlyContinue
}
# When -Exe is the installed copy itself, there's nothing to copy, and
# Copy-Item would refuse to copy a file onto itself.
if ((Resolve-Path -LiteralPath $Exe).ProviderPath -ne $target) {
    Copy-Item -Force -LiteralPath $Exe -Destination $target
}
# A downloaded exe carries the Mark of the Web, which Copy-Item keeps. It
# would make Windows ask before starting the unsigned exe, also at logon,
# where nobody may see the prompt.
Unblock-File -LiteralPath $target

$arguments = "--listen 0.0.0.0:$Port$gameArg"

if ($NoAutostart) {
    if ($task) { Unregister-ScheduledTask -TaskName $taskName -TaskPath "\" -Confirm:$false }
} else {
    # A task of the user's own, run at their own logon only, in their
    # session, with their rights: a standard user can register that
    # without administrator rights. The program has no console, so no
    # window shows. Not stopped after the default 3 days, nor on battery.
    # Priority 5 is a normal process (the default 7 is below normal, with
    # lower I/O priority too, which slows installing mods while a game runs).
    $action = New-ScheduledTaskAction -Execute $target -Argument $arguments -WorkingDirectory $dir
    # The same user as the owner filter above.
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $me
    $principal = New-ScheduledTaskPrincipal -UserId $me -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) `
        -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -Priority 5
    Register-ScheduledTask -TaskName $taskName -TaskPath "\" -Action $action -Trigger $trigger `
        -Principal $principal -Settings $settings -Description "Manage game mods from your phone" -Force | Out-Null
}
# The task replaces the shortcut of an older install; -NoAutostart removes
# it either way.
Remove-Item -Force -LiteralPath $linkPath -ErrorAction SilentlyContinue

# The rule allows the program rather than a port, so it stays right when
# the script runs again with another -Port. Each Windows user has their own
# copy of the program, so each gets their own rule. It only lets in the
# local network, so not a forwarded port or a VPN.
$rule = "Mod Remote web page ($userName)"
function Test-FirewallRule {
    foreach ($r in @(Get-NetFirewallRule -DisplayName $rule -ErrorAction SilentlyContinue)) {
        $program = ($r | Get-NetFirewallApplicationFilter).Program
        $remote = @(($r | Get-NetFirewallAddressFilter).RemoteAddress)
        $ports = $r | Get-NetFirewallPortFilter
        # A rule someone switched off or changed in the firewall settings
        # doesn't count either, so running the script again fixes it.
        $private = $r.Profile -eq 'Any' -or $r.Profile.ToString() -match 'Private'
        if ($r.Enabled -eq 'True' -and $r.Action -eq 'Allow' -and $r.Direction -eq 'Inbound' -and
            $private -and $program -eq $target -and $remote -contains "LocalSubnet" -and
            $ports.Protocol -eq 'TCP' -and $ports.LocalPort -eq 'Any') { return $true }
    }
    return $false
}
# Cancelling Windows's own "has blocked some features of this app" prompt,
# which shows when the program listens without a rule letting it in (e.g.
# when the administrator prompt below was declined), adds inbound Block
# rules for the program. They win over the Allow rule, so they go too.
function Test-BlockRule {
    $filters = Get-NetFirewallApplicationFilter | Where-Object { $_.Program -eq $target }
    [bool]($filters | Get-NetFirewallRule |
        Where-Object { $_.Enabled -eq 'True' -and $_.Direction -eq 'Inbound' -and $_.Action -eq 'Block' })
}
if (-not (Test-FirewallRule) -or (Test-BlockRule)) {
    Write-Host "Letting Mod Remote through the firewall from the local network (needs administrator rights)..."
    $name = $rule -replace "'", "''"
    $program = $target -replace "'", "''"
    # A rule of that name for another path, switched off, limited to
    # another protocol or port, or from an older install that let in any
    # address, is replaced. Block rules for the program are removed.
    $cmd = "Remove-NetFirewallRule -DisplayName '$name' -ErrorAction SilentlyContinue; " +
        "Get-NetFirewallApplicationFilter | Where-Object { `$_.Program -eq '$program' } | Get-NetFirewallRule | " +
        "Where-Object { `$_.Direction -eq 'Inbound' -and `$_.Action -eq 'Block' } | Remove-NetFirewallRule; " +
        "New-NetFirewallRule -DisplayName '$name' -Direction Inbound -Action Allow -Protocol TCP -Profile Private -RemoteAddress LocalSubnet -Program '$program'"
    # Already elevated, as over ssh as an administrator, which gets a full
    # token and where nobody could answer a prompt: run it here. Otherwise
    # declining the prompt throws; a command that fails in the elevated
    # window doesn't, so look for the rule afterwards either way.
    $identity = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    try {
        if ($identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            & ([scriptblock]::Create($cmd))
        } else {
            Start-Process powershell -Verb RunAs -Wait -ArgumentList "-NoProfile", "-Command", $cmd
        }
    } catch { }
    if (-not (Test-FirewallRule) -or (Test-BlockRule)) {
        Write-Warning "The firewall rule wasn't added, or a rule blocking Mod Remote wasn't removed, so the phone may not reach the PC. Run install.ps1 again to retry."
    }
}

if ($NoAutostart) {
    Write-Host "Installed to $target. Nothing starts it: that is up to whatever runs it at logon."
    exit 0
}

# Started through the task, as at logon: in the user's desktop session,
# also when this script runs over ssh, where a program started directly
# would be in the ssh session and end when it disconnects. The task only
# runs while the user is logged on at the PC.
# The task's action is the program itself, so the task is Running exactly
# while the program runs. Start-ScheduledTask only queues the run, so wait
# up to 15 s for it to start, or to have run and ended.
$lastRun = (Get-ScheduledTaskInfo -TaskName $taskName -TaskPath "\").LastRunTime
try { Start-ScheduledTask -TaskName $taskName -TaskPath "\" } catch { }
function Get-TaskState { (Get-ScheduledTask -TaskName $taskName -TaskPath "\").State }
$deadline = (Get-Date).AddSeconds(15)
do {
    Start-Sleep -Milliseconds 500
    # LastRunTime first: once it has changed, a State read after it is
    # Running unless the run really ended. The other way round, a run that
    # starts between the two reads looks like one that already ended.
    $info = Get-ScheduledTaskInfo -TaskName $taskName -TaskPath "\"
    $state = Get-TaskState
} while ($state -ne 'Running' -and $info.LastRunTime -eq $lastRun -and (Get-Date) -lt $deadline)
# It exits right away when it can't start, e.g. when another program has
# the port, so it must still be running a moment later.
if ($state -eq 'Running') {
    Start-Sleep -Seconds 2
    $state = Get-TaskState
    $info = Get-ScheduledTaskInfo -TaskName $taskName -TaskPath "\"
}
if ($state -ne 'Running') {
    # The run didn't happen, or Task Scheduler refused it because the user
    # isn't logged on (0x800710E0, "the operator or administrator has
    # refused the request"; 0x8007052E, a logon failure).
    # In decimal: Windows PowerShell reads 0x800710E0 as a negative Int32.
    $notLoggedOn = @([uint32]2147946720, [uint32]2147943726) -contains [uint32]$info.LastTaskResult
    if ($info.LastRunTime -eq $lastRun -or $notLoggedOn) {
        Write-Host "Installed to $target. It couldn't start now (you aren't logged on at the PC), so it starts at your next logon there."
        Write-Host "Your Wi-Fi network must be set to Private in Windows for the phone to reach it."
        exit 0
    }
    # Why is in the log.
    Write-Warning "Installed to $target, but it stopped right after starting. See why in $env:APPDATA\modremote\server.log"
    exit 1
}
Write-Host "Installed to $target and started it. It starts again at every logon."
Write-Host "A browser opens on this PC to choose a PIN the first time."
Write-Host "Log: $env:APPDATA\modremote\server.log"
Write-Host "Your Wi-Fi network must be set to Private in Windows for the phone to reach it."

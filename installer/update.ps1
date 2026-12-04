<#
.SYNOPSIS
    Registers, or removes, the task that updates the installed WinDict.

.DESCRIPTION
    The installer registers a scheduled task, "WinDict Update", that runs
    the installed WinDict.exe with --apply-update, elevated, as the user who
    installed WinDict: a task with the highest privileges starts without
    asking, and only administrators can change what it runs. "Update app"
    in WinDict's tray menu starts the task, so updating doesn't ask for
    permission.

    WinDict.exe then downloads the latest release's setup, checks it against
    the SHA-256 GitHub publishes for it, closes WinDict and runs the setup
    silently, writing what it did to update.log beside it (see
    src/update.rs). The setup signs WinDict again if UI access is on.

.PARAMETER Register
    Registers the task. The installer runs this.

.PARAMETER Unregister
    Removes the task. The uninstaller runs this.
#>
#Requires -RunAsAdministrator
param(
    [switch]$Register,
    [switch]$Unregister
)

$ErrorActionPreference = 'Stop'
# Runs elevated: modules come only from the system's folders, not ones the
# user can write to. Those come from Windows, not from environment
# variables, which the user can change. Only .NET until then: a cmdlet
# such as Join-Path would load its module from the folders the user set.
$System = [Environment]::SystemDirectory
$env:PSModulePath = @(
    [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), 'WindowsPowerShell\Modules')
    [IO.Path]::Combine($System, 'WindowsPowerShell\v1.0\Modules')
) -join ';'
$Task = 'WinDict Update'

# Whether only administrators, SYSTEM and TrustedInstaller can change what's
# in the folder: nobody else can write to it, delete or rename it, change
# its permissions or take it over, nor delete, rename or take over a folder
# it's in. A folder that's a link to another fails, as does any doubt.
function Test-AdminOnlyFolder([string]$Path) {
    $trusted = @(
        'S-1-5-18'      # SYSTEM
        'S-1-5-32-544'  # Administrators
        'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'  # TrustedInstaller
    )
    $sid = [Security.Principal.SecurityIdentifier]
    # WriteData, AppendData, DeleteSubdirectoriesAndFiles, Delete,
    # ChangePermissions, TakeOwnership, GENERIC_ALL, GENERIC_WRITE.
    $mask = 0x2 -bor 0x4 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x10000000 -bor 0x40000000
    # On the folders it's in, creating things beside it is harmless.
    $parentMask = 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x10000000
    try {
        $dir = [IO.DirectoryInfo]::new([IO.Path]::GetFullPath($Path))
        while ($dir) {
            if (-not $dir.Exists) { return $false }
            if ($dir.Attributes -band [IO.FileAttributes]::ReparsePoint) { return $false }
            $acl = $dir.GetAccessControl()
            if ($trusted -notcontains $acl.GetOwner($sid).Value) { return $false }
            foreach ($rule in $acl.GetAccessRules($true, $true, $sid)) {
                if ($rule.AccessControlType -ne [Security.AccessControl.AccessControlType]::Allow) { continue }
                if ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) { continue }
                if ($trusted -contains $rule.IdentityReference.Value) { continue }
                if ([int]$rule.FileSystemRights -band $mask) { return $false }
            }
            $dir = $dir.Parent
            $mask = $parentMask
        }
        return $true
    } catch {
        return $false
    }
}

if ($Unregister) {
    Unregister-ScheduledTask -TaskName $Task -Confirm:$false -ErrorAction SilentlyContinue
    return
}
if (-not $Register) {
    throw 'Pass -Register or -Unregister.'
}
# The task runs WinDict.exe, from beside this script, elevated: never from a
# folder others than administrators can change.
if (-not (Test-AdminOnlyFolder $PSScriptRoot)) {
    throw "Users other than administrators can change $PSScriptRoot, so WinDict can't update itself from there."
}
$windict = Join-Path $PSScriptRoot 'WinDict.exe'
if (-not (Test-Path -LiteralPath $windict -PathType Leaf)) {
    throw "$windict isn't there."
}
$action = New-ScheduledTaskAction -Execute $windict -Argument '--apply-update' -WorkingDirectory $PSScriptRoot
$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
# Only the download runs in the task: the setup runs once it has ended.
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit (New-TimeSpan -Minutes 10)
Register-ScheduledTask -TaskName $Task -Action $action -Principal $principal -Settings $settings `
    -Description 'Installs the latest WinDict when "Update app" is chosen in its tray menu.' `
    -Force | Out-Null

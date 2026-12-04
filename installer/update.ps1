<#
.SYNOPSIS
    Updates the installed WinDict to the latest release.

.DESCRIPTION
    The installer registers a scheduled task, "WinDict Update", that runs this
    script elevated, as the user who installed WinDict, with no window: a task
    with the highest privileges starts without asking, and only
    administrators can change what it runs. "Update app" in WinDict's tray
    menu starts the task, so updating doesn't ask for permission.

    The script downloads the latest release's setup, checks it against the
    SHA-256 GitHub publishes for it and runs it silently. The setup closes
    WinDict, signs it again if UI access is on, and starts it again.

.PARAMETER Register
    Registers the task, to run this script. The installer runs this.

.PARAMETER Unregister
    Removes the task. The uninstaller runs this.
#>
#Requires -RunAsAdministrator
param(
    [switch]$Register,
    [switch]$Unregister
)

$ErrorActionPreference = 'Stop'
# Any app of the user can start the task: modules come only from the
# system's folders, not ones the user can write to. Those come from
# Windows, not from environment variables, which the user can change.
# Only .NET until then: a cmdlet such as Join-Path would load its module
# from the folders the user set.
$System = [Environment]::SystemDirectory
$env:PSModulePath = @(
    [IO.Path]::Combine([Environment]::GetFolderPath('ProgramFiles'), 'WindowsPowerShell\Modules')
    [IO.Path]::Combine($System, 'WindowsPowerShell\v1.0\Modules')
) -join ';'
$Explorer = Join-Path ([Environment]::GetFolderPath('Windows')) 'explorer.exe'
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
# The task runs this script elevated, and downloads the setup beside it:
# never from a folder others than administrators can change.
if (-not (Test-AdminOnlyFolder $PSScriptRoot)) {
    throw "Users other than administrators can change $PSScriptRoot, so WinDict can't update itself from there."
}
if ($Register) {
    $powershell = Join-Path $System 'WindowsPowerShell\v1.0\powershell.exe'
    $action = New-ScheduledTaskAction -Execute (Join-Path $System 'conhost.exe') `
        -Argument "--headless `"$powershell`" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$PSCommandPath`""
    $user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -ExecutionTimeLimit (New-TimeSpan -Minutes 10)
    Register-ScheduledTask -TaskName $Task -Action $action -Principal $principal -Settings $settings `
        -Description 'Installs the latest WinDict when "Update app" is chosen in its tray menu.' `
        -Force | Out-Null
    return
}

# Windows PowerShell 5.1 defaults to older TLS and a slow progress bar.
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ProgressPreference = 'SilentlyContinue'

$Api = 'https://api.github.com/repos/BosioPietro/WinDict/releases/latest'
# What the setup wrote when it installed WinDict: only administrators can
# change it. The AppId is installer/windict.iss's.
$Uninstall = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{DDA83B7B-331F-48D2-BD93-4B1945B33E32}_is1'

# "v1.2.3" or "1.2.3" as a version, or $null.
function ConvertTo-Version([string]$Tag) {
    if ($Tag -match '^v?(\d+)\.(\d+)\.(\d+)$') {
        return [version]::new([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
    }
    return $null
}

# The download goes where only administrators can write (checked above), so
# nothing can swap it before it runs elevated.
$work = Join-Path $PSScriptRoot ".download-$([guid]::NewGuid())"
try {
    $release = Invoke-RestMethod $Api
    # Any app of the user can start the task, but only to update: never to
    # put back an older release, or this one again.
    $latest = ConvertTo-Version $release.tag_name
    if (-not $latest) { throw "Release $($release.tag_name) isn't a version" }
    $installed = ConvertTo-Version (Get-ItemProperty $Uninstall -Name DisplayVersion).DisplayVersion
    if (-not $installed -or $latest -le $installed) { throw "WinDict $installed is up to date" }
    # The setup built for this PC's processor: the ARM one is marked, the
    # x64 one, which came first, isn't.
    $mark = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { '-arm64' } else { '' }
    $name = "WinDict-$($release.tag_name)$mark-setup.exe"
    $asset = $release.assets | Where-Object name -eq $name | Select-Object -First 1
    if (-not $asset) { throw "Release $($release.tag_name) has no $name" }
    # GitHub publishes the SHA-256 of each file.
    if ($asset.digest -match '^sha256:([0-9a-fA-F]{64})$') {
        $sha256 = $Matches[1]
    } else {
        throw "Release $($release.tag_name) has no digest for $name"
    }
    New-Item -ItemType Directory $work | Out-Null
    $setup = Join-Path $work $name
    Invoke-WebRequest $asset.browser_download_url -OutFile $setup -UseBasicParsing
    if ((Get-FileHash $setup -Algorithm SHA256).Hash -ne $sha256) {
        throw "$name was damaged in the download"
    }
    $process = Start-Process $setup -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' `
        -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "$name failed ($($process.ExitCode))" }
} catch {
    # Nobody sees an update fail: at least WinDict comes back.
    $target = Join-Path $PSScriptRoot 'WinDict.exe'
    $running = Get-Process -Name WinDict, WinDict-uiaccess -ErrorAction SilentlyContinue
    if ((Test-Path $target) -and -not $running) {
        Start-Process $Explorer -ArgumentList "`"$target`""
    }
} finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}

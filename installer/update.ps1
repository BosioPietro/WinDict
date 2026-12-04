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
# Where release files are downloaded from: the URL is built from the tag and
# the file's name, both checked, never taken as the API gives it.
$Downloads = 'https://github.com/BosioPietro/WinDict/releases/download'
# Anything bigger isn't a WinDict setup (as src/update.rs's MAX_SIZE).
$MaxSize = 64MB
# The task is stopped after 10 minutes, which skips the cleanup below: the
# download gives up well before.
$ApiTimeout = 30
$DownloadTimeout = [TimeSpan]::FromMinutes(5)
# What the setup wrote when it installed WinDict: only administrators can
# change it. The AppId is installer/windict.iss's.
$Uninstall = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\{DDA83B7B-331F-48D2-BD93-4B1945B33E32}_is1'
# Nobody sees the task run: what it did, and why it failed, is written here,
# beside this script, where only administrators can write.
$Log = Join-Path $PSScriptRoot 'update.log'

# Adds a line to the log, starting it again once it's grown big. Never fails.
function Write-Log([string]$Message) {
    try {
        $file = [IO.FileInfo]::new($Log)
        if ($file.Exists -and $file.Length -gt 256KB) { $file.Delete() }
        $stamp = [DateTime]::Now.ToString('yyyy-MM-dd HH:mm:ss')
        [IO.File]::AppendAllText($Log, "$stamp $Message`r`n")
    } catch {}
}

# "v1.2.3" or "1.2.3" as a version, or $null. Nothing else is one, so a tag
# that is one is safe in a URL.
function ConvertTo-Version([string]$Tag) {
    if ($Tag -match '^v?(\d{1,9})\.(\d{1,9})\.(\d{1,9})\z') {
        return [version]::new([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
    }
    return $null
}

# The processor the executable at $Path was built for: the Machine field of
# its PE header, such as 0x8664 for x64 and 0xAA64 for ARM64.
function Get-PeMachine([string]$Path) {
    $stream = [IO.File]::Open($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    try {
        $reader = [IO.BinaryReader]::new($stream)
        if ($stream.Length -lt 0x40 -or $reader.ReadUInt16() -ne 0x5A4D) { throw "$Path isn't an executable" }
        $stream.Position = 0x3C
        $header = $reader.ReadUInt32()
        if ($header -gt $stream.Length - 6) { throw "$Path isn't an executable" }
        $stream.Position = $header
        if ($reader.ReadUInt32() -ne 0x4550) { throw "$Path isn't an executable" }
        return [int]$reader.ReadUInt16()
    } finally {
        $stream.Dispose()
    }
}

# What a release's files for $Machine are marked with, before "-setup.exe".
function Get-ArchMark([int]$Machine) {
    switch ($Machine) {
        0x8664 { return '' }
        0xAA64 { return '-arm64' }
        default { throw "WinDict was built for a processor no release is for ($('0x{0:X4}' -f $Machine))" }
    }
}

# Downloads $Url to $Path, which must be $Size bytes, all of it within
# $Within: stops as soon as it's bigger, slower or redirected off HTTPS.
function Save-Download([string]$Url, [string]$Path, [long]$Size, [TimeSpan]$Within) {
    $deadline = [DateTime]::UtcNow + $Within
    $request = [Net.HttpWebRequest]::Create($Url)
    $request.Timeout = $ApiTimeout * 1000
    $request.ReadWriteTimeout = $ApiTimeout * 1000
    $request.UserAgent = 'WinDict-update'
    $response = $request.GetResponse()
    try {
        if ($response.ResponseUri.Scheme -ne 'https') { throw "The download was redirected off HTTPS" }
        if ($response.ContentLength -gt $Size) { throw "The download is bigger than $Size bytes" }
        $in = $response.GetResponseStream()
        $out = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        try {
            $buffer = [byte[]]::new(65536)
            $total = 0L
            while (($read = $in.Read($buffer, 0, $buffer.Length)) -gt 0) {
                $total += $read
                if ($total -gt $Size) { throw "The download is bigger than $Size bytes" }
                if ([DateTime]::UtcNow -gt $deadline) { throw "The download took longer than $Within" }
                $out.Write($buffer, 0, $read)
            }
        } finally {
            $out.Dispose()
            $in.Dispose()
        }
        if ($total -ne $Size) { throw "The download is $total bytes, not $Size" }
    } finally {
        $response.Dispose()
    }
}

# The download goes where only administrators can write (checked above), so
# nothing can swap it before it runs elevated.
$work = Join-Path $PSScriptRoot ".download-$([guid]::NewGuid())"
$failed = $false
try {
    $release = Invoke-RestMethod $Api -TimeoutSec $ApiTimeout -UseBasicParsing
    # Any app of the user can start the task, but only to update: never to
    # put back an older release, or this one again.
    $tag = [string]$release.tag_name
    $latest = ConvertTo-Version $tag
    if (-not $latest) { throw "Release $tag isn't a version" }
    $installed = ConvertTo-Version (Get-ItemProperty $Uninstall -Name DisplayVersion).DisplayVersion
    if (-not $installed) { throw "The installed version isn't known" }
    if ($latest -le $installed) {
        Write-Log "WinDict $installed is up to date (latest is $tag)"
        return
    }
    # The setup built for the processor the installed WinDict was built for,
    # as src/update.rs picks it: the ARM one is marked, the x64 one, which
    # came first, isn't. Read from WinDict.exe itself, not from
    # PROCESSOR_ARCHITECTURE, which says x64 under emulation on ARM and
    # which the user can set.
    $mark = Get-ArchMark (Get-PeMachine (Join-Path $PSScriptRoot 'WinDict.exe'))
    $name = "WinDict-$tag$mark-setup.exe"
    $asset = $release.assets | Where-Object name -CEQ $name | Select-Object -First 1
    if (-not $asset) { throw "Release $tag has no $name" }
    $size = $asset.size -as [long]
    if (-not $size -or $size -le 0 -or $size -gt $MaxSize) {
        throw "Release $tag's $name is $($asset.size) bytes, not up to $MaxSize"
    }
    # GitHub publishes the SHA-256 of each file.
    if ($asset.digest -match '^sha256:([0-9a-fA-F]{64})\z') {
        $sha256 = $Matches[1]
    } else {
        throw "Release $tag has no digest for $name"
    }
    New-Item -ItemType Directory $work | Out-Null
    $setup = Join-Path $work $name
    Save-Download "$Downloads/$tag/$name" $setup $size $DownloadTimeout
    if ((Get-FileHash $setup -Algorithm SHA256).Hash -ne $sha256) {
        throw "$name was damaged in the download"
    }
    $process = Start-Process $setup -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' `
        -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "$name failed ($($process.ExitCode))" }
    Write-Log "Updated WinDict $installed to $tag"
} catch {
    $failed = $true
    Write-Log "Update failed: $($_.Exception.Message)`r`n$($_.ScriptStackTrace)"
    # Nobody sees an update fail: at least WinDict comes back, unless this
    # user's installed copy is still running. Another copy, portable or in
    # another user's session, doesn't count.
    try {
        $target = Join-Path $PSScriptRoot 'WinDict.exe'
        $exes = @($target, (Join-Path $PSScriptRoot 'WinDict-uiaccess.exe'))
        $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
        $running = Get-Process -Name WinDict, WinDict-uiaccess -ErrorAction SilentlyContinue |
            Where-Object { $_.SessionId -eq $session -and $_.Path -and $exes -contains $_.Path }
        if ((Test-Path $target) -and -not $running) {
            Start-Process $Explorer -ArgumentList "`"$target`""
        }
    } catch {
        Write-Log "WinDict couldn't be started again: $($_.Exception.Message)"
    }
} finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
# So Task Scheduler's Last Run Result shows it.
if ($failed) { exit 1 }

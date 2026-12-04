<#
.SYNOPSIS
    Turns UI access on or off for the installed WinDict.

.DESCRIPTION
    Windows only lets an app draw above Start and Search if it runs with
    "UI access", which requires the executable to be:
      1. built with uiAccess="true" in its manifest (cargo feature `uiaccess`),
      2. signed by a certificate the machine trusts,
      3. installed in a protected folder such as C:\Program Files.

    The installer takes care of 1 and 3, putting WinDict-uiaccess.exe beside
    WinDict.exe unsigned; this script does 2. It creates a fresh self-signed
    code-signing certificate, signs WinDict-uiaccess.exe with it, deletes
    the certificate's private key, so nothing else can ever be signed with
    it, and only then trusts it on this machine. It records the choice as
    UIAccess in HKLM\Software\WinDict, where WinDict.exe reads it to start
    WinDict-uiaccess.exe in its place.

    Run it elevated, with one of:
      -Enable   signs WinDict-uiaccess.exe and turns UI access on.
      -Resign   signs it again if UI access is on: the installer runs this
                after every install, since an update replaces the signed file.
      -Disable  turns UI access off and removes the certificates.

    With -Restart, WinDict is then started again, so the build that runs
    is the one the choice calls for; WinDict passes it when the user turns
    UI access on or off (see src/installed.rs). Only the WinDict installed
    here and running in this session is stopped. If the script fails,
    WinDict keeps running, or is started again without UI access if
    WinDict-uiaccess.exe had to be stopped to be signed, to say so.
#>
#Requires -RunAsAdministrator
param(
    [switch]$Enable,
    [switch]$Resign,
    [switch]$Disable,
    [switch]$Restart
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
$Explorer = Join-Path ([Environment]::GetFolderPath('Windows')) 'explorer.exe'

$Exe = Join-Path $PSScriptRoot 'WinDict-uiaccess.exe'
$Key = 'HKLM:\Software\WinDict'
$Subject = 'CN=WinDict Local Code Signing'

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

function Remove-WinDictCertificates {
    Get-ChildItem Cert:\LocalMachine\Root, Cert:\LocalMachine\TrustedPublisher |
        Where-Object Subject -eq $Subject |
        Remove-Item
    # A signing certificate left with its key by a run cut short, before it
    # could delete it: the key goes with it.
    Get-ChildItem Cert:\LocalMachine\My |
        Where-Object Subject -eq $Subject |
        ForEach-Object { Remove-Item "Cert:\LocalMachine\My\$($_.Thumbprint)" -DeleteKey }
}

# UI access off: what WinDict.exe would start in its place isn't trusted.
function Disable-UIAccess {
    Remove-ItemProperty $Key -Name UIAccess -ErrorAction SilentlyContinue
    Remove-WinDictCertificates
}

# Stops the WinDict installed here running in this session, as $Names, and
# waits for it to exit, so its files can be signed. One run from elsewhere,
# or in another user's session, is left alone. Returns whether it ran.
function Stop-WinDict([string[]]$Names) {
    $session = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $running = @($Names | ForEach-Object { [Diagnostics.Process]::GetProcessesByName($_) } |
        Where-Object {
            $_.SessionId -eq $session -and $_.Path -and
            $_.Path.StartsWith("$PSScriptRoot\", 'OrdinalIgnoreCase')
        })
    foreach ($process in $running) {
        try {
            $process.Kill()
            [void]$process.WaitForExit(5000)
        } catch { }
    }
    return $running.Count -gt 0
}

# Through Explorer, so WinDict runs as the user, not elevated.
function Start-WinDict {
    Start-Process $Explorer -ArgumentList "`"$(Join-Path $PSScriptRoot 'WinDict.exe')`""
}

function Restart-WinDict {
    if (-not $Restart) { return }
    [void](Stop-WinDict 'WinDict', 'WinDict-uiaccess')
    Start-WinDict
}

if ($Disable) {
    Disable-UIAccess
    Restart-WinDict
    return
}
if (-not ($Enable -or $Resign)) { throw 'Pass -Enable, -Resign or -Disable.' }
if ($Resign) {
    $on = Get-ItemProperty $Key -Name UIAccess -ErrorAction SilentlyContinue
    if (-not $on -or $on.UIAccess -ne 1) { return }
}
$stopped = $false
try {
    # What's signed and the certificate the machine trusts are both in this
    # folder: never one others than administrators can change. Windows
    # grants UI access only in such a folder anyway.
    if (-not (Test-AdminOnlyFolder $PSScriptRoot)) {
        throw "Users other than administrators can change $PSScriptRoot, so WinDict can't have UI access there."
    }
    if (-not (Test-Path $Exe)) { throw "Executable not found: $Exe" }
    # A running WinDict-uiaccess.exe can't be signed: it's stopped first,
    # when WinDict is to be restarted anyway. The installer stops it itself
    # before -Resign.
    if ($Restart) { $stopped = Stop-WinDict 'WinDict-uiaccess' }

    # A fresh certificate every time; old ones are removed. Its key is made
    # in the machine's store, which only administrators can read, not the
    # user's.
    Remove-WinDictCertificates
    $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject $Subject `
        -CertStoreLocation Cert:\LocalMachine\My -KeyExportPolicy NonExportable `
        -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 `
        -NotAfter (Get-Date).AddYears(20)
    # Exported where only administrators can write, so it can't be swapped
    # before it's trusted.
    $cer = Join-Path $PSScriptRoot "windict-$($cert.Thumbprint).cer"
    try {
        # Signed while nothing trusts the certificate yet, which Windows
        # reports but doesn't stop.
        Set-AuthenticodeSignature -FilePath $Exe -Certificate $cert -HashAlgorithm SHA256 | Out-Null
        Export-Certificate -Cert $cert -FilePath $cer | Out-Null
    } finally {
        # Without its private key the certificate can't sign anything else:
        # it's gone before the machine trusts it, whatever happens.
        Remove-Item "Cert:\LocalMachine\My\$($cert.Thumbprint)" -DeleteKey
    }
    try {
        Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
        Import-Certificate -FilePath $cer -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null
    } finally {
        Remove-Item $cer -ErrorAction SilentlyContinue
    }
    $signature = Get-AuthenticodeSignature -FilePath $Exe
    if ($signature.Status -ne 'Valid') {
        throw "Signing failed: $($signature.StatusMessage)"
    }

    if (-not (Test-Path $Key)) { New-Item $Key | Out-Null }
    Set-ItemProperty $Key -Name UIAccess -Value 1 -Type DWord
} catch {
    # Not left on with WinDict-uiaccess.exe unsigned or untrusted, as when
    # -Resign fails after an update replaced it: WinDict.exe would keep
    # trying to start it. The failure reported is the one that got here.
    $failure = $_
    try { Disable-UIAccess } catch { }
    # The WinDict stopped to sign it comes back, without UI access, to say
    # it failed.
    if ($stopped) { try { Start-WinDict } catch { } }
    throw $failure
}
Restart-WinDict

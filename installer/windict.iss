; The WinDict installer: what WinGet installs, and what "Update app" runs.
;
; It installs to Program Files, the only kind of place where Windows lets an
; app have UI access, and puts two builds there: WinDict.exe, which every
; shortcut and the Run entry start, and WinDict-uiaccess.exe, which can show
; the card above Start and Search once uiaccess.ps1 has signed it. When UI
; access is on, WinDict.exe hands over to it (see src/installed.rs).
;
; An update replaces both builds, so after every install the signing is done
; again for those who turned UI access on. update.ps1 registers the scheduled
; task that runs WinDict.exe --apply-update, which downloads and runs the
; latest setup (src/update.rs). wd.exe is WinDict on the command line, and
; the folder is put on the PATH for it.
;
; Build with the three executables in ..\dist:
;     iscc /DVersion=0.26.0 installer\windict.iss
; For Windows on ARM, with the executables built for it in another folder,
; and Arm64 defined: the setup is then marked -arm64, and installs only there.
;     iscc /DVersion=0.26.0 /DArm64 /DDist=..\dist\arm64 installer\windict.iss

#ifndef Version
  #error Pass the version: iscc /DVersion=x.y.z
#endif
#ifndef Dist
  #define Dist "..\dist"
#endif

#define EnvironmentKey "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"

#ifdef Arm64
  #define Arch "arm64"
  #define Mark "-arm64"
#else
  #define Arch "x64compatible"
  #define Mark ""
#endif

[Setup]
; Never change it: it's how Windows and WinGet know an install is WinDict's.
AppId={{DDA83B7B-331F-48D2-BD93-4B1945B33E32}
AppName=WinDict
AppVersion={#Version}
AppVerName=WinDict {#Version}
AppPublisher=Bosio Pietro
AppPublisherURL=https://windict.bosio.zip
AppSupportURL=https://github.com/BosioPietro/WinDict/issues
AppUpdatesURL=https://github.com/BosioPietro/WinDict/releases
VersionInfoVersion={#Version}
DefaultDirName={autopf}\WinDict
; Hidden, but /DIR= still picks the folder: PrepareToInstall refuses any
; other, as scripts run elevated from it (IsProtectedDir).
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=admin
ArchitecturesAllowed={#Arch}
ArchitecturesInstallIn64BitMode={#Arch}
; It closes WinDict itself, and starts it again if it was running.
CloseApplications=no
OutputDir={#Dist}
; Not published as it is: the setup people download, WinGet and "Update app"
; run carries it (src/setup.rs), as WinDict-v<version>-setup.exe.
OutputBaseFilename=WinDict-v{#Version}{#Mark}-inno
SetupIconFile=..\assets\windict.ico
UninstallDisplayIcon={app}\WinDict.exe
LicenseFile=..\LICENSE
WizardStyle=modern
Compression=lzma2/ultra64
SolidCompression=yes
; The PATH, for wd.
ChangesEnvironment=yes

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Files]
Source: "{#Dist}\WinDict.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Dist}\WinDict-uiaccess.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Dist}\wd.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "uiaccess.ps1"; DestDir: "{app}"; Flags: ignoreversion
Source: "update.ps1"; DestDir: "{app}"; Flags: ignoreversion

[UninstallDelete]
; Where older versions of update.ps1 downloaded the setup.
Type: filesandordirs; Name: "{app}\.download-*"
Type: files; Name: "{app}\update.log"
; Inno only removes folders it created itself.
Type: dirifempty; Name: "{app}"

[Registry]
; How WinDict tells it's the installed copy. uiaccess.ps1 adds UIAccess here.
Root: HKLM; Subkey: "Software\WinDict"; ValueType: string; ValueName: "InstallDir"; ValueData: "{app}"; Flags: uninsdeletekey
; So wd can be run from any folder. Uninstalling takes it off (RemovePath).
Root: HKLM; Subkey: "{#EnvironmentKey}"; ValueType: expandsz; ValueName: "Path"; ValueData: "{code:AddedPath}"; Check: NeedsAddPath

[Icons]
; The ID WinDict gives itself (src/jumplist.rs), so its Jump List's tasks
; show under this shortcut in Start.
Name: "{autoprograms}\WinDict"; Filename: "{app}\WinDict.exe"; AppUserModelID: "BosioPietro.WinDict"

[Run]
; In order, before WinDict starts again: the new WinDict-uiaccess.exe isn't
; signed yet. If signing fails, WinDict.exe runs without UI access instead.
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File ""{app}\uiaccess.ps1"" -Resign"; Flags: runhidden; Check: IsProtectedDir
Filename: "{sys}\WindowsPowerShell\v1.0\powershell.exe"; Parameters: "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File ""{app}\update.ps1"" -Register"; Flags: runhidden; Check: IsProtectedDir
; Through Explorer, so WinDict runs as the user, not elevated like Setup.
Filename: "{win}\explorer.exe"; Parameters: """{app}\WinDict.exe"""; Description: "{cm:LaunchProgram,WinDict}"; Flags: postinstall nowait skipifsilent
; Silent, as the update task (src/update.rs) and the setup people download
; (src/setup.rs) run it: WinDict comes back if it was running. The update
; task closes WinDict first, and starts it again itself. The setup's own "Open" button may
; start it once more, which exits at once as one is running (src/lib.rs).
Filename: "{win}\explorer.exe"; Parameters: """{app}\WinDict.exe"""; Flags: nowait skipifnotsilent; Check: WasRunning

[Code]
var
  Running: Boolean;

function WasRunning: Boolean;
begin
  Result := Running;
end;

{ Whether WinDict is in Program Files\WinDict, the folder Setup picks. The
  scripts beside it run elevated, the update task among them, and WinDict
  gets UI access from there: nowhere a user could change them, as in a
  folder passed with /DIR= (or WinGet's --location), is allowed. }
function IsProtectedDir: Boolean;
begin
  Result := CompareText(
    RemoveBackslashUnlessRoot(ExpandFileName(ExpandConstant('{app}'))),
    RemoveBackslashUnlessRoot(ExpandFileName(ExpandConstant('{autopf}\WinDict')))) = 0;
end;

{ Runs one of the scripts installed beside WinDict. }
function RunScript(const Script, Params: String): Boolean;
var
  Code: Integer;
begin
  if not IsProtectedDir then
  begin
    Log('Not running ' + Script + ': ' + ExpandConstant('{app}') + ' isn''t Program Files\WinDict');
    Result := False;
    Exit;
  end;
  Result := Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' +
      ExpandConstant('{app}\') + Script + '" ' + Params,
    '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
  if not Result then
    Log(Script + ' ' + Params + ' failed');
end;

{ Stops the WinDict installed here, so its files can be replaced, but not
  a copy run from elsewhere; returns whether it ran. A wd installed here
  is stopped too, as it holds wd.exe while it reads what's piped to it:
  a silent update would otherwise fail to replace it. It doesn't count as
  WinDict running, which is started again if it was. }
function StopWinDict: Boolean;
var
  Code: Integer;
  Dir: String;
begin
  Dir := ExpandConstant('{app}\');
  StringChangeEx(Dir, '''', '''''', True);
  { The command exits with 0 when it stopped WinDict, 1 when it didn't run.
    It runs elevated, so it uses only .NET and PowerShell's built-in
    cmdlets: one like Get-Process would load its module from the folders
    in PSModulePath, which the user can change. }
  Result := Exec(ExpandConstant('{sys}\WindowsPowerShell\v1.0\powershell.exe'),
    '-NoProfile -NonInteractive -Command "function Find($n) { ' +
      '[Diagnostics.Process]::GetProcessesByName($n) | ' +
      'Where-Object { $_.Path -and $_.Path.StartsWith(''' + Dir + ''', ' +
      '''OrdinalIgnoreCase'') } }; $p = @(''WinDict'', ''WinDict-uiaccess'' | ' +
      'ForEach-Object { Find $_ }); $p + @(Find ''wd'') | ForEach-Object { try { $_.Kill(); ' +
      '[void]$_.WaitForExit(5000) } catch {} }; if ($p) { exit 0 } else { exit 1 }"',
    '', SW_HIDE, ewWaitUntilTerminated, Code) and (Code = 0);
  if Result then
    Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  if not IsProtectedDir then
  begin
    Result := 'WinDict can only be installed in ' + ExpandConstant('{autopf}\WinDict') +
      ', where only administrators can change it, not in ' + ExpandConstant('{app}') + '.';
    Exit;
  end;
  Running := StopWinDict;
  Result := '';
end;

{ Whether the folder WinDict is in isn't on the PATH yet, written with a
  trailing backslash or without. }
function NeedsAddPath: Boolean;
var
  Paths: String;
begin
  if RegQueryStringValue(HKLM, '{#EnvironmentKey}', 'Path', Paths) then
  begin
    Paths := ';' + Lowercase(Paths) + ';';
    StringChangeEx(Paths, '\;', ';', True);
    Result := Pos(';' + Lowercase(RemoveBackslashUnlessRoot(ExpandConstant('{app}'))) + ';',
      Paths) = 0;
  end
  else
    Result := True;
end;

{ The PATH with the folder WinDict is in added: never after an empty entry,
  as one ending with a semicolon would leave. }
function AddedPath(Param: String): String;
var
  Paths: String;
begin
  if not RegQueryStringValue(HKLM, '{#EnvironmentKey}', 'Path', Paths) then
    Paths := '';
  while (Length(Paths) > 0) and (Paths[Length(Paths)] = ';') do
    Delete(Paths, Length(Paths), 1);
  if Paths = '' then
    Result := ExpandConstant('{app}')
  else
    Result := Paths + ';' + ExpandConstant('{app}');
end;

{ Takes the folder WinDict is in off the PATH again. }
procedure RemovePath;
var
  Paths, Dir: String;
  At: Integer;
begin
  if not RegQueryStringValue(HKLM, '{#EnvironmentKey}', 'Path', Paths) then
    Exit;
  { Between semicolons, so it's never part of another folder's name. }
  Dir := ';' + Lowercase(ExpandConstant('{app}')) + ';';
  Paths := ';' + Paths + ';';
  At := Pos(Dir, Lowercase(Paths));
  if At = 0 then
    Exit;
  Delete(Paths, At, Length(Dir) - 1);
  Paths := Copy(Paths, 2, Length(Paths) - 2);
  RegWriteExpandStringValue(HKLM, '{#EnvironmentKey}', 'Path', Paths);
end;

{ Removes "Start with Windows", if it starts this copy. }
procedure RemoveAutostart;
var
  Command: String;
begin
  if RegQueryStringValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run',
      'WinDict', Command) and
    (Pos(Lowercase(ExpandConstant('{app}\')), Lowercase(Command)) > 0) then
    RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'WinDict');
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Code: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    StopWinDict;
    RunScript('uiaccess.ps1', '-Disable');
    { From a folder others could change, the script isn't run: the task
      goes without it. }
    if not RunScript('update.ps1', '-Unregister') and not IsProtectedDir then
      Exec(ExpandConstant('{sys}\schtasks.exe'), '/Delete /TN "WinDict Update" /F',
        '', SW_HIDE, ewWaitUntilTerminated, Code);
    RemoveAutostart;
    RemovePath;
  end;
end;

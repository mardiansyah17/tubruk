; Windows installer (Inno Setup 6), built by release.sh from dist/tubruk/ into dist/tubruk-setup.exe.
; Per-user like the VS Code "User Installer": no UAC, into %LOCALAPPDATA%\Programs\Tubruk, so the
; updater can run it silently (/SILENT) and the app is reopened through [Run].
; Don't change AppId: it is the uninstall/upgrade key in the registry.

#ifndef Version
  #error Run through release.sh (iscc -DVersion=x.y.z installer.iss)
#endif

[Setup]
AppId={{E3198ABA-4A6E-4E99-ABBC-9EA3C649D1C8}
AppName=Tubruk
AppVersion={#Version}
AppVerName=Tubruk {#Version}
AppPublisher=Tubruk
VersionInfoVersion={#Version}
DefaultDirName={autopf}\Tubruk
DefaultGroupName=Tubruk
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=dist
OutputBaseFilename=tubruk-setup
SetupIconFile=crates\app\resources\tubruk.ico
UninstallDisplayIcon={app}\tubruk.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesEnvironment=yes
; Close Tubruk (and language servers from node\) still running before files are overwritten.
CloseApplications=force
RestartApplications=no

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: addtopath; Description: "Add to PATH (lets you run 'tubruk' from a terminal)"; GroupDescription: "Other:"

[Files]
; The old folder is cleaned first so files no longer shipped (e.g. an old Node version) are not left behind.
Source: "dist\tubruk\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[InstallDelete]
Type: filesandordirs; Name: "{app}\node"

[Icons]
Name: "{group}\Tubruk"; Filename: "{app}\tubruk.exe"
Name: "{autodesktop}\Tubruk"; Filename: "{app}\tubruk.exe"; Tasks: desktopicon

[Registry]
; Add {app} to the user PATH (HKCU) once; removed again on uninstall via [Code].
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath(ExpandConstant('{app}'))

[Run]
; No skipifsilent: after a silent update from the updater, Tubruk is reopened.
Filename: "{app}\tubruk.exe"; Description: "{cm:LaunchProgram,Tubruk}"; Flags: nowait postinstall

[Code]
function NeedsAddPath(Dir: string): Boolean;
var
  Path: string;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
    Path := '';
  Result := Pos(';' + Uppercase(Dir) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Path, Dir: string;
  P: Integer;
begin
  if CurUninstallStep <> usPostUninstall then
    exit;
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
    exit;
  Dir := ';' + ExpandConstant('{app}');
  P := Pos(Uppercase(Dir), Uppercase(Path));
  if P > 0 then
  begin
    Delete(Path, P, Length(Dir));
    RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Path);
  end;
end;

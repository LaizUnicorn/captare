; Inno Setup script - build with: iscc packaging\windows\captare.iss
; (after packaging\windows\fetch-ffmpeg.ps1 target\release, which adds ffmpeg.exe)
#define AppVersion "0.1.12"
[Setup]
AppId={{6E2C8C0B-6B9B-4E0C-9F3B-0C6A3D9F2A11}
AppName=Captare
AppVersion={#AppVersion}
AppPublisher=Captare contributors
DefaultDirName={localappdata}\Programs\Captare
DefaultGroupName=Captare
PrivilegesRequired=lowest
OutputDir=..\..\target
OutputBaseFilename=Captare-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
ArchitecturesInstallIn64BitMode=x64compatible
WizardStyle=modern
SetupIconFile=..\..\assets\icons\captare.ico
UninstallDisplayIcon={app}\captare.exe

[Files]
Source: "..\..\target\release\captare.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
; Screen recording and the video tools.
Source: "..\..\target\release\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\FFmpeg-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\FFmpeg-README.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Captare"; Filename: "{app}\captare.exe"

[Tasks]
; Only asked once: afterwards it is a setting in Captare, which an update must not undo.
Name: autostart; Description: "Start Captare when I sign in"; Check: FirstInstall

[Registry]
; The same value as Captare's own setting (ui/autostart.rs).
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Captare"; ValueData: """{app}\captare.exe"" --background"; Tasks: autostart
; "Upload with Captare" in Explorer's context menu (per-user). An update doesn't bring it
; back when it was switched off in Captare.
Root: HKCU; Subkey: "Software\Classes\*\shell\CaptareUpload"; ValueType: string; ValueData: "Upload with Captare"; Flags: uninsdeletekey; Check: WantsUploadMenu
Root: HKCU; Subkey: "Software\Classes\*\shell\CaptareUpload\command"; ValueType: string; ValueData: """{app}\captare.exe"" upload ""%1"""; Check: WantsUploadMenu

[Run]
; Starts Captare when the installer finishes: a ticked box on the last page, and in silent
; installs only when asked with /LAUNCH=1 (Captare's updater does).
Filename: "{app}\captare.exe"; Description: "Launch Captare"; Flags: nowait postinstall; Check: ShouldLaunch

[UninstallRun]
; Closes Captare (its program file would stay behind) and removes what it added to Windows
; itself: Explorer entries, starting at sign-in, the notification name.
Filename: "{app}\captare.exe"; Parameters: "quit --timeout 30 --uninstall"; Flags: runhidden skipifdoesntexist; RunOnceId: "CaptareCleanUp"

[Code]
var
  IsUpdate, HadUploadMenu: Boolean;

function FirstInstall: Boolean;
begin
  Result := not IsUpdate;
end;

function WantsUploadMenu: Boolean;
begin
  Result := FirstInstall or HadUploadMenu;
end;

function InitializeSetup: Boolean;
begin
  Result := True;
  IsUpdate := RegKeyExists(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{6E2C8C0B-6B9B-4E0C-9F3B-0C6A3D9F2A11}_is1');
  HadUploadMenu := RegKeyExists(HKCU, 'Software\Classes\*\shell\CaptareUpload');
  { The .msi package uses the same folder: removing one of the two would break the other. }
  if FirstInstall and RegValueExists(HKCU, 'Software\Captare\Installer', 'App') then
  begin
    SuppressibleMsgBox('Captare is already installed with the .msi package. Update it with the .msi, or uninstall it in Settings > Apps first. Your settings and captures are kept.', mbError, MB_OK, IDOK);
    Result := False;
  end;
end;

function ShouldLaunch: Boolean;
begin
  Result := (not WizardSilent) or (ExpandConstant('{param:LAUNCH|0}') = '1');
end;

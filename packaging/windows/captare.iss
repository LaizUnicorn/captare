; Inno Setup script - build with: iscc packaging\windows\captare.iss
; (after packaging\windows\fetch-ffmpeg.ps1 target\release, which adds ffmpeg.exe)
#define AppVersion "0.1.7"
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
; Screen recording and the video tools.
Source: "..\..\target\release\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\FFmpeg-LICENSE.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\FFmpeg-README.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\Captare"; Filename: "{app}\captare.exe"
Name: "{userstartup}\Captare"; Filename: "{app}\captare.exe"; Parameters: "--background"; Tasks: autostart

[Tasks]
Name: autostart; Description: "Start Captare when I sign in"

[Registry]
; "Upload with Captare" in Explorer's context menu (per-user).
Root: HKCU; Subkey: "Software\Classes\*\shell\CaptareUpload"; ValueType: string; ValueData: "Upload with Captare"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\*\shell\CaptareUpload\command"; ValueType: string; ValueData: """{app}\captare.exe"" upload ""%1"""

[Run]
; Starts Captare when the installer finishes: a ticked box on the last page, and in silent
; installs only when asked with /LAUNCH=1 (Captare's updater does).
Filename: "{app}\captare.exe"; Description: "Launch Captare"; Flags: nowait postinstall; Check: ShouldLaunch

[Code]
function ShouldLaunch: Boolean;
begin
  Result := (not WizardSilent) or (ExpandConstant('{param:LAUNCH|0}') = '1');
end;

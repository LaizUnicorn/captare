; Inno Setup script - build with: iscc packaging\windows\captare.iss
; (after cargo build --release -p captare -p captare-console, then, on its own,
; cargo build --release -p captare-media --features worker --bin captare-media)
#define AppVersion "0.1.40"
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
; The install folder goes on the user's PATH (below), so open terminals hear about it.
ChangesEnvironment=yes

[Files]
Source: "..\..\target\release\captare.exe"; DestDir: "{app}"; Flags: ignoreversion
; The console launcher (crates/captare-console): `captare` in cmd and PowerShell picks
; captare.com before captare.exe and so waits for it, with its output and exit code.
Source: "..\..\target\release\captare-console.exe"; DestDir: "{app}"; DestName: "captare.com"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
; Captare's media helper: screen recording, conversions and the video previews. Captare
; looks for it only beside captare.exe.
Source: "..\..\target\release\captare-media.exe"; DestDir: "{app}"; Flags: ignoreversion
; What Captare contains from other projects, and the licences of the codecs captare-media
; links (built from third_party\codecs).
Source: "..\..\NOTICE"; DestDir: "{app}"; DestName: "NOTICE.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\x264\COPYING"; DestDir: "{app}\licenses"; DestName: "x264-COPYING.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\x265\COPYING"; DestDir: "{app}\licenses"; DestName: "x265-COPYING.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\libvpx\LICENSE"; DestDir: "{app}\licenses"; DestName: "libvpx-LICENSE.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\svt-av1\LICENSE.md"; DestDir: "{app}\licenses"; DestName: "svt-av1-LICENSE.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\opus\COPYING"; DestDir: "{app}\licenses"; DestName: "opus-COPYING.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\libwebp\COPYING"; DestDir: "{app}\licenses"; DestName: "libwebp-COPYING.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\dav1d\COPYING"; DestDir: "{app}\licenses"; DestName: "dav1d-COPYING.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\libde265\COPYING"; DestDir: "{app}\licenses"; DestName: "libde265-COPYING.txt"; Flags: ignoreversion
Source: "..\..\third_party\codecs\lame\COPYING"; DestDir: "{app}\licenses"; DestName: "lame-COPYING.txt"; Flags: ignoreversion
Source: "..\..\crates\captare-media\src\jpeg2000\LICENSE"; DestDir: "{app}\licenses"; DestName: "openjpeg-LICENSE.txt"; Flags: ignoreversion

[InstallDelete]
; The FFmpeg that versions before captare-media brought along.
Type: files; Name: "{app}\ffmpeg.exe"
Type: files; Name: "{app}\FFmpeg-LICENSE.txt"
Type: files; Name: "{app}\FFmpeg-README.txt"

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
; The install folder on the user's own PATH, so "captare" works in any new terminal (it
; finds captare.com). Added once if missing; taken out again on uninstall (see [Code]).
Root: HKCU; Subkey: "Environment"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Check: NotOnPath(ExpandConstant('{app}'))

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

{ Whether `Dir` is one of the entries of the user's PATH (any case, with or without a
  trailing backslash). }
function OnPath(Dir: string; Path: string): Boolean;
var
  Rest, Entry: string;
  P: Integer;
begin
  Result := False;
  Rest := Path + ';';
  Dir := RemoveBackslashUnlessRoot(Dir);
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    Entry := RemoveBackslashUnlessRoot(Trim(Copy(Rest, 1, P - 1)));
    Delete(Rest, 1, P);
    if CompareText(Entry, Dir) = 0 then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function NotOnPath(Dir: string): Boolean;
var
  Path: string;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
    Path := '';
  Result := not OnPath(Dir, Path);
end;

{ Uninstalling takes the install folder off the user's PATH again, leaving every other
  entry as it was. }
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Path, Rest, Entry, Kept, Dir: string;
  P: Integer;
begin
  if CurUninstallStep <> usPostUninstall then
    Exit;
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', Path) then
    Exit;
  Dir := RemoveBackslashUnlessRoot(ExpandConstant('{app}'));
  if not OnPath(Dir, Path) then
    Exit;
  Kept := '';
  Rest := Path + ';';
  while Rest <> '' do
  begin
    P := Pos(';', Rest);
    Entry := Copy(Rest, 1, P - 1);
    Delete(Rest, 1, P);
    if (Trim(Entry) <> '') and (CompareText(RemoveBackslashUnlessRoot(Trim(Entry)), Dir) <> 0) then
    begin
      if Kept <> '' then
        Kept := Kept + ';';
      Kept := Kept + Entry;
    end;
  end;
  RegWriteExpandStringValue(HKCU, 'Environment', 'Path', Kept);
end;

function ShouldLaunch: Boolean;
begin
  Result := (not WizardSilent) or (ExpandConstant('{param:LAUNCH|0}') = '1');
end;

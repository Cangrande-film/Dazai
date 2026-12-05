; Inno Setup script for Dazai: a per-user install (no admin rights needed) with Start menu and
; desktop shortcuts.
;
; Build: cargo build --release --target-dir target/dist-build, copy the exe to dist\Dazai.exe, then
;   "%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe" installer\dazai.iss
; Output: dist\DazaiSetup.exe
;
; Progress is safe: the app keeps everything (progress.json, reviews.jsonl, your words, caches)
; in %APPDATA%\Dazai, which this installer never writes to or deletes, not even on uninstall.
; As a precaution, setup copies progress.json to progress.before-install.json first.

#define AppName "Dazai"
#define AppVersion "0.4.0"

[Setup]
AppId={{6B0E3D52-6F0B-4C3A-9C6E-DA2A1D0A7E11}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Dazai
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=DazaiSetup
SetupIconFile=..\assets\dazai.ico
UninstallDisplayIcon={app}\Dazai.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible
ArchitecturesAllowed=x64compatible
; Close a running Dazai before replacing its exe (it saves on every answer, so nothing is lost).
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"

[Files]
Source: "..\dist\Dazai.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\EBGaramond-OFL.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\dist\KleeOne-OFL.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\dist\JMdict-LICENSE.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\dist\Examples-LICENSE.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\Dazai.exe"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{userdesktop}\{#AppName}"; Filename: "{app}\Dazai.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\Dazai.exe"; Description: "Open Dazai now"; Flags: nowait postinstall skipifsilent

[Code]
// Extra safety copy of the progress file before anything is installed.
procedure CurStepChanged(CurStep: TSetupStep);
var
  Progress: String;
begin
  if CurStep = ssInstall then
  begin
    Progress := ExpandConstant('{userappdata}\Dazai\progress.json');
    if FileExists(Progress) then
      CopyFile(Progress, ExpandConstant('{userappdata}\Dazai\progress.before-install.json'), False);
  end;
end;

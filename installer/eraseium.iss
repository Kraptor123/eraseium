; Build: cargo build --release --features gui   then   ISCC installer\eraseium.iss
#define AppName "Eraseium"
; The release workflow passes /DAppVersion=<tag>; local builds use this one.
#ifndef AppVersion
  #define AppVersion "0.2.1"
#endif
#define Bin "..\target\release"

[Setup]
AppId={{6B0E4D52-3C1A-4F6B-9D0B-4B7A2E5C9A11}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Eraseium
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
UninstallDisplayName={#AppName}
OutputDir=Output
OutputBaseFilename=Eraseium-Setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
ArchitecturesInstallIn64BitMode=x64compatible
; per-user by default (no admin prompt); the dialog lets the user choose all-users
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
WizardStyle=modern
SetupIconFile=../assets/eraseium.ico
UninstallDisplayIcon={app}\eraseium-gui.exe

[Tasks]
Name: "shellmenu"; Description: "Add ""Shred with Eraseium"" to the right-click menu of files and folders"; GroupDescription: "Explorer integration:"
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "{#Bin}\eraseium-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\eraseium.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\eraseium-gui.exe"
Name: "{group}\Uninstall {#AppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\eraseium-gui.exe"; Tasks: desktopicon

; Classic context-menu verbs (Windows 11: under "Show more options").
; The GUI opens with the clicked item loaded; nothing is deleted until the user confirms there.
[Registry]
Root: HKA; Subkey: "Software\Classes\*\shell\Eraseium"; ValueType: string; ValueData: "Shred with Eraseium"; Tasks: shellmenu; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\*\shell\Eraseium"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\eraseium-gui.exe"; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\*\shell\Eraseium\command"; ValueType: string; ValueData: """{app}\eraseium-gui.exe"" ""%1"""; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\Eraseium"; ValueType: string; ValueData: "Shred with Eraseium"; Tasks: shellmenu; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Directory\shell\Eraseium"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\eraseium-gui.exe"; Tasks: shellmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\Eraseium\command"; ValueType: string; ValueData: """{app}\eraseium-gui.exe"" ""%1"""; Tasks: shellmenu

[Run]
Filename: "{app}\eraseium-gui.exe"; Description: "Launch {#AppName}"; Flags: nowait postinstall skipifsilent

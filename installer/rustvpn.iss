; RustVPN Windows installer (Inno Setup 6).
; Build with: pwsh -File scripts/build-installer.ps1
; The script passes /DAppVersion=<version from Cargo.toml>.
;
; This file is intentionally ASCII-only so it compiles regardless of the
; file encoding ISCC assumes.

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif

#define AppName "RustVPN"
#define AppExe "rustvpn-app.exe"

[Setup]
; AppId identifies the product for upgrades and uninstall. Never change it.
AppId={{6B0E1D57-3C55-4C1B-9E0A-5E0D9B7C2A41}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher=RustVPN
AppPublisherURL=https://github.com/coke770911/RustVPN-app
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Per-user install by default (no UAC prompt); the user may choose "all users".
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=RustVPN-Setup-{#AppVersion}
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
SetupIconFile=..\assets\icon\rustvpn.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName} {#AppVersion}
VersionInfoVersion={#AppVersion}
; Close a running instance before replacing the executable.
CloseApplications=yes
; Do not reuse the task selection of an earlier install: versions up to 0.1.12
; left the desktop shortcut unchecked by default, and upgrades would keep it off.
UsePreviousTasks=no

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
Source: "..\target\release\{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\docs\USER_GUIDE.md"; DestDir: "{app}\docs"; Flags: ignoreversion
Source: "..\docs\ARCHITECTURE.md"; DestDir: "{app}\docs"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent

; Settings (%APPDATA%\RustVPN\config.json) and the saved password in Windows
; Credential Manager are user data and are deliberately left in place on uninstall.

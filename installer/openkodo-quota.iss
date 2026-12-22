; Inno Setup script for the per-user Windows installer.
; CI passes the package version: ISCC.exe /DAppVersion=0.1.0 installer\openkodo-quota.iss
#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

[Setup]
AppId={{A7D3E9B4-6C1F-4A2B-8D5E-1B9C3F7A2E44}
AppName=OpenKodo Quota
AppVersion={#AppVersion}
AppPublisher=vasilvestre
DefaultDirName={localappdata}\Programs\OpenKodoQuota
DefaultGroupName=OpenKodo Quota
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=openkodo-quota-setup-{#AppVersion}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayName=OpenKodo Quota
VersionInfoVersion={#AppVersion}
VersionInfoProductName=OpenKodo Quota
VersionInfoDescription=OpenKodo Quota installer

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "french"; MessagesFile: "compiler:Languages\French.isl"

[Files]
Source: "..\target\release\openkodo-quota.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\OpenKodo Quota"; Filename: "{app}\openkodo-quota.exe"

[Run]
Filename: "{app}\openkodo-quota.exe"; Description: "{cm:LaunchProgram,OpenKodo Quota}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\openkodo-quota.exe"; Parameters: "--set-login off"; Flags: runhidden; RunOnceId: "RemoveStartup"

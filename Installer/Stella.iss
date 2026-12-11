#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

[Setup]
AppId={{E8F1C650-BD3C-4A49-B3C4-45A60C71E8AB}
AppName=Stella
AppVersion={#MyAppVersion}
AppPublisher=Stella
LicenseFile=..\LICENSE
DefaultDirName={localappdata}\Programs\Stella
DefaultGroupName=Stella
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
OutputDir=..\ci-build\out\installer
OutputBaseFilename=Stella-Setup-x64
SetupIconFile=..\Icons\Logo\Stella.ico
UninstallDisplayIcon={app}\Icons\Logo\Stella.ico
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "..\ci-build\out\dist\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Stella"; Filename: "{app}\Stella.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Icons\Logo\Stella.ico"
Name: "{autodesktop}\Stella"; Filename: "{app}\Stella.exe"; WorkingDir: "{app}"; IconFilename: "{app}\Icons\Logo\Stella.ico"; Tasks: desktopicon

[Run]
Filename: "{app}\Stella.exe"; Description: "Launch Stella"; WorkingDir: "{app}"; Flags: postinstall nowait skipifsilent

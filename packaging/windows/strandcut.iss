; Strandcut Windows Installer (Inno Setup 6)
; Bundles strandcut-app.exe + whisper-cli.exe (+ DLLs) + optional ffmpeg.exe
; Build:
;   cargo build --release -p strandcut-app
;   iscc packaging/windows/strandcut.iss

#define AppName "Strandcut"
#define AppVersion "0.1.11"
#define AppPublisher "Strandcut"
#define AppExeName "strandcut-app.exe"
#define WhisperDir "D:\Tools\whisper-cpp\Release"

[Setup]
AppId={{7B2E4C9A-3F1D-4E58-9A12-8C6F0B5D2E41}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
OutputDir=..\..\target\installer
OutputBaseFilename=Strandcut-Setup-{#AppVersion}-x64
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible

[Languages]
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#WhisperDir}\whisper-cli.exe"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "{#WhisperDir}\*.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExeName}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

; Instalador de SimpleRec (Inno Setup 6).
; construir.ps1 define Version, Origen y Salida; los valores por defecto permiten
; compilar a mano si dist\ ya tiene simplerec.exe y LICENCIAS.txt.

#ifndef Version
  #define Version "1.0.0"
#endif
#ifndef Origen
  #define Origen "..\dist"
#endif
#ifndef Salida
  #define Salida "..\dist"
#endif

[Setup]
AppId={{B7E4C2A1-9D3F-4A6B-8C5E-1F2D3A4B5C07}
AppName=SimpleRec
AppVersion={#Version}
AppVerName=SimpleRec {#Version}
AppPublisher=SimpleRec
DefaultDirName={localappdata}\Programs\SimpleRec
DefaultGroupName=SimpleRec
DisableProgramGroupPage=yes
DisableWelcomePage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.19041
; La app crea este mutex al arrancar: si está abierta, el instalador pide cerrarla.
AppMutex=SimpleRec-abierta
CloseApplications=yes
RestartApplications=no
OutputDir={#Salida}
OutputBaseFilename=SimpleRec-{#Version}-instalador
SetupIconFile=..\crates\app\assets\icono.ico
UninstallDisplayIcon={app}\simplerec.exe
UninstallDisplayName=SimpleRec
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#Origen}\simplerec.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Origen}\LICENCIAS.txt"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\SimpleRec\SimpleRec"; Filename: "{app}\simplerec.exe"; Comment: "Grabadora de pantalla y voz para tutoriales"
Name: "{autoprograms}\SimpleRec\Desinstalar SimpleRec"; Filename: "{uninstallexe}"; Comment: "Desinstala SimpleRec sin borrar tus vídeos ni tus ajustes"
Name: "{autodesktop}\SimpleRec"; Filename: "{app}\simplerec.exe"; Comment: "Grabadora de pantalla y voz para tutoriales"; Tasks: desktopicon

[Run]
Filename: "{app}\simplerec.exe"; Description: "{cm:LaunchProgram,SimpleRec}"; Flags: nowait postinstall skipifsilent

; Instalador do Bifrost v2 para Windows (Inno Setup 6).
; Compilado no CI com: iscc /DVersao=0.1.0 /DOrigem=<pasta com os .exe> packaging\windows\bifrost.iss

#ifndef Versao
  #define Versao "0.1.0"
#endif
#ifndef Origem
  #define Origem "..\..\dist\windows"
#endif

[Setup]
AppId={{6C2B9F2E-6A43-4C7F-9C1B-B1F05B1F7E10}
AppName=Bifrost
AppVersion={#Versao}
AppPublisher=Clevs
DefaultDirName={autopf}\Bifrost
DefaultGroupName=Bifrost
OutputBaseFilename=Bifrost-{#Versao}-windows-instalador
OutputDir=..\..\dist
SetupIconFile=bifrost.ico
UninstallDisplayIcon={app}\bifrost-particulas.exe
Compression=lzma2
SolidCompression=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequiredOverridesAllowed=dialog
WizardStyle=modern

[Languages]
Name: "pt"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[Files]
Source: "{#Origem}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{group}\Bifrost partículas"; Filename: "{app}\bifrost-particulas.exe"
Name: "{group}\Bifrost prova (Windows)"; Filename: "{cmd}"; Parameters: "/k ""{app}\bifrost-prova-windows.exe"" --listar"; WorkingDir: "{userdocs}"
Name: "{group}\Como testar"; Filename: "{app}\COMO-TESTAR.md"
Name: "{group}\Desinstalar Bifrost"; Filename: "{uninstallexe}"

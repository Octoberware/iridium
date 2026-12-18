#define AppName "Iridium"
#define AppPublisher "Octoberware"
#define AppExeName "iridium.exe"
#define AppVersion GetEnv("IRIDIUM_VERSION")
#define SourceDir GetEnv("IRIDIUM_SOURCE_DIR")
#define OutputDir GetEnv("IRIDIUM_OUTPUT_DIR")
#define OutputBaseFilename GetEnv("IRIDIUM_OUTPUT_BASE_FILENAME")

[Setup]
AppId={#AppId}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL=https://octoberware.com/
AppSupportURL=https://octoberware.com/
AppUpdatesURL=https://octoberware.com/
DefaultDirName={localappdata}\Programs\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
LicenseFile={#SourceDir}\inno\license.rtf
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
SetupIconFile={#SourceDir}\assets\windows\iridium.ico
UninstallDisplayIcon={app}\{#AppExeName}
VersionInfoVersion={#AppVersion}
VersionInfoCompany={#AppPublisher}
VersionInfoDescription={#AppName} Installer
VersionInfoProductName={#AppName}
VersionInfoProductVersion={#AppVersion}
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
CloseApplications=yes
RestartApplications=no
ChangesAssociations=yes
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\target\packaging\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; AppUserModelID: "com.octoberware.iridium"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExeName}"; WorkingDir: "{app}"; Tasks: desktopicon; AppUserModelID: "com.octoberware.iridium"

[Registry]
Root: HKCU; Subkey: "Software\Iridium\Capabilities"; ValueType: string; ValueName: "ApplicationDescription"; ValueData: "Iridium"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iridium\Capabilities"; ValueType: string; ValueName: "ApplicationIcon"; ValueData: "{app}\{#AppExeName},0"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iridium\Capabilities"; ValueType: string; ValueName: "ApplicationName"; ValueData: "Iridium"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iridium\Capabilities\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName},1"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iridium\Capabilities\URLAssociations"; ValueType: string; ValueName: "iridium"; ValueData: "iridium"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iridium\Capabilities\URLAssociations"; ValueType: string; ValueName: "irc"; ValueData: "irc"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Iridium\Capabilities\URLAssociations"; ValueType: string; ValueName: "ircs"; ValueData: "ircs"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\RegisteredApplications"; ValueType: string; ValueName: "Iridium"; ValueData: "Software\Iridium\Capabilities"; Flags: uninsdeletevalue

Root: HKCU; Subkey: "Software\Classes\iridium"; ValueType: string; ValueName: ""; ValueData: "URL:Iridium"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\iridium"; ValueType: string; ValueName: "FriendlyTypeName"; ValueData: "Iridium URL"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\iridium"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\iridium\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\{#AppExeName},1"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\iridium\shell"; ValueType: string; ValueName: ""; ValueData: "open"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\iridium\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExeName}"" ""%1"""; Flags: uninsdeletekey

[Run]
Filename: "{app}\{#AppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(AppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent

[Code]
const
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall';

function IsIridiumMsiInstall(Root: Integer; Subkey: String): Boolean;
var
  DisplayName: String;
  Publisher: String;
  WindowsInstaller: Cardinal;
begin
  Result := False;
  WindowsInstaller := 0;

  if not RegQueryStringValue(Root, UninstallKey + '\' + Subkey, 'DisplayName', DisplayName) then
    Exit;

  if CompareText(DisplayName, 'Iridium') <> 0 then
    Exit;

  RegQueryStringValue(Root, UninstallKey + '\' + Subkey, 'Publisher', Publisher);
  RegQueryDWordValue(Root, UninstallKey + '\' + Subkey, 'WindowsInstaller', WindowsInstaller);

  Result := (CompareText(Publisher, 'Octoberware') = 0) and (WindowsInstaller = 1);
end;

function FindIridiumMsiInstall(Root: Integer; var ProductCode: String): Boolean;
var
  Subkeys: TArrayOfString;
  Index: Integer;
begin
  Result := False;

  if not RegGetSubkeyNames(Root, UninstallKey, Subkeys) then
    Exit;

  for Index := 0 to GetArrayLength(Subkeys) - 1 do
  begin
    if IsIridiumMsiInstall(Root, Subkeys[Index])
      and (Length(Subkeys[Index]) = 38)
      and (Pos('{', Subkeys[Index]) = 1)
      and (Subkeys[Index][38] = '}') then
    begin
      ProductCode := Subkeys[Index];
      Result := True;
      Exit;
    end;
  end;
end;

function UninstallIridiumMsi(ProductCode: String): Boolean;
var
  ResultCode: Integer;
begin
  Result :=
    ShellExec('runas', ExpandConstant('{sys}\msiexec.exe'), '/x ' + ProductCode + ' /passive /norestart',
      '', SW_SHOW, ewWaitUntilTerminated, ResultCode)
    and ((ResultCode = 0) or (ResultCode = 3010));
end;

procedure CloseRunningIridium();
var
  ResultCode: Integer;
begin
  Log('Closing any running Iridium process before installing files.');
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/im {#AppExeName} /t',
    '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function InitializeSetup(): Boolean;
var
  ProductCode: String;
  Root: Integer;
begin
  Result := True;

  if FindIridiumMsiInstall(HKLM64, ProductCode) then
    Root := HKLM64
  else if FindIridiumMsiInstall(HKLM32, ProductCode) then
    Root := HKLM32
  else
    Exit;

  Log('Found existing Iridium MSI installation in registry root ' + IntToStr(Root) + ': ' + ProductCode);

  if MsgBox('Setup found an existing Iridium MSI installation. It must be removed before installing this per-user version.' #13#13 +
            'Setup will ask Windows for permission to uninstall the existing MSI installation.',
            mbConfirmation, MB_YESNO) <> IDYES then
  begin
    Result := False;
    Exit;
  end;

  if not UninstallIridiumMsi(ProductCode) then
  begin
    MsgBox('Setup could not uninstall the existing Iridium MSI installation. Please approve the Windows permission prompt, or remove Iridium from Windows Settings and run this installer again.',
      mbError, MB_OK);
    Result := False;
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
    CloseRunningIridium();
end;

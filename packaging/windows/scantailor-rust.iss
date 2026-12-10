; The Windows installer, built with Inno Setup 6 (https://jrsoftware.org/isinfo.php) by the
; release workflow, after `cargo build --release`:
;
;   iscc /DAppVersion=0.1.0 packaging\windows\scantailor-rust.iss
;
; It writes dist\ScanTailorRust-<version>-windows-x64-setup.exe. The user chooses between an
; installation for all users (in Program Files, as administrator) and one for the current user
; only (in %LOCALAPPDATA%\Programs, no administrator rights needed).

#ifndef AppVersion
  #error Give the version: iscc /DAppVersion=x.y.z
#endif
; The version without a pre-release suffix (0.2.0 of 0.2.0-beta.1), for the file version.
#define NumericVersion Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)
; The folder of the programs.
#ifndef BinDir
  #define BinDir "..\..\target\release"
#endif

#define AppName "ScanTailor Rust"
#define AppExe "scantailor-gui.exe"
#define Repository "https://github.com/lrrosa/ScanTailorRust"
; Registry keys of the installation (under HKLM or HKCU).
#define AppKey "Software\" + AppName
#define McpKey AppKey + "\Mcp"

[Setup]
; Identifies the application for upgrades and the uninstaller: never change it.
AppId={{CA4CB07C-38BE-4934-A315-DC3D7A5FA659}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=ScanTailor Rust contributors
AppPublisherURL={#Repository}
AppSupportURL={#Repository}/issues
AppUpdatesURL={#Repository}/releases
VersionInfoVersion={#NumericVersion}
DefaultDirName={autopf}\{#AppName}
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=commandline dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
ChangesEnvironment=yes
UninstallDisplayIcon={app}\{#AppExe}
; Made from packaging/icons/scantailor-rust.svg, like the icon of scantailor-gui.exe.
SetupIconFile=..\icons\scantailor-rust.ico
WizardStyle=modern
ShowLanguageDialog=auto
Compression=lzma2/max
SolidCompression=yes
OutputDir=..\..\dist
OutputBaseFilename=ScanTailorRust-{#AppVersion}-windows-x64-setup

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"
Name: "brazilianportuguese"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"

[CustomMessages]
english.CommandLine=Command line:
english.AddToPath=Add the command-line programs (scantailor-cli, scantailor-mcp) to the PATH
brazilianportuguese.CommandLine=Linha de comando:
brazilianportuguese.AddToPath=Adicionar os programas de linha de comando (scantailor-cli, scantailor-mcp) ao PATH
english.Mcp=MCP server (scantailor-mcp), for AI agents:
english.RegisterClaude=Register it in Claude Code (claude mcp add)
english.RegisterCodex=Register it in Codex (codex mcp add)
english.RegisterFailed=The MCP server could not be registered in %1 (is it installed?). You can do it later with:%n%n"%2" --register %3
english.UnregisterFailed=The MCP server could not be removed from %1 for this account. If it was registered for another account, remove it there with:%n%n%2
brazilianportuguese.Mcp=Servidor MCP (scantailor-mcp), para agentes de IA:
brazilianportuguese.RegisterClaude=Registrar no Claude Code (claude mcp add)
brazilianportuguese.RegisterCodex=Registrar no Codex (codex mcp add)
brazilianportuguese.RegisterFailed=Falha ao registrar o servidor MCP no %1: confira se ele foi instalado. Para registrar depois, use:%n%n"%2" --register %3
brazilianportuguese.UnregisterFailed=Falha ao remover o servidor MCP do %1 nesta conta. Se ele foi registrado em outra conta, remova-o nela com:%n%n%2

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "{cm:AddToPath}"; GroupDescription: "{cm:CommandLine}"; Flags: unchecked
; See RegisterMcp below; the uninstaller takes the registration out again (UnregisterMcp).
Name: "registerclaude"; Description: "{cm:RegisterClaude}"; GroupDescription: "{cm:Mcp}"; Flags: unchecked
Name: "registercodex"; Description: "{cm:RegisterCodex}"; GroupDescription: "{cm:Mcp}"; Flags: unchecked

[Files]
Source: "{#BinDir}\scantailor-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\scantailor-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\scantailor-mcp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\..\NOTICE-ScanTailor.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; The PATH of the user, or of the system for an installation for all users (HKA).
Root: HKA; Subkey: "{code:EnvironmentKey}"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath('{app}')
; The clients the MCP server was registered in, for the uninstaller (UnregisterMcp).
Root: HKA; Subkey: "{#AppKey}"; Flags: uninsdeletekeyifempty; Tasks: registerclaude or registercodex
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "claude"; ValueData: 1; Flags: uninsdeletekey; Tasks: registerclaude
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "codex"; ValueData: 1; Flags: uninsdeletekey; Tasks: registercodex

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
; The application again after an update it ran (see crates/gui/src/update.rs), as the user who
; ran it rather than as an administrator.
Filename: "{app}\{#AppExe}"; Flags: nowait runasoriginaluser; Check: RelaunchAfterUpdate

[Code]
// The application runs the installer of a new version silently, with /RELAUNCH=1: then the
// installer starts it again once it is updated. Upgrades keep the folder, the tasks and the
// installation for all users or the current one of before (UsePreviousAppDir, UsePreviousTasks,
// UsePreviousPrivileges).
function RelaunchAfterUpdate: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:relaunch|0}') = '1');
end;

// Registers the MCP server in the client Client (claude or codex), as the user who ran the
// installer: an installation for all users runs as administrator, maybe of another account.
procedure RegisterMcp(Client, Name: String);
var
  Exe: String;
  ResultCode: Integer;
begin
  Exe := ExpandConstant('{app}\scantailor-mcp.exe');
  if not ExecAsOriginalUser(Exe, '--register ' + Client, '', SW_HIDE, ewWaitUntilTerminated,
      ResultCode) or (ResultCode <> 0) then
  begin
    Log(Format('Registering the MCP server in %s failed (%d)', [Name, ResultCode]));
    if not WizardSilent then
      MsgBox(FmtMessage(CustomMessage('RegisterFailed'), [Name, Exe, Client]), mbInformation,
        MB_OK);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep <> ssPostInstall then
    exit;
  if WizardIsTaskSelected('registerclaude') then
    RegisterMcp('claude', 'Claude Code');
  if WizardIsTaskSelected('registercodex') then
    RegisterMcp('codex', 'Codex');
end;

function EnvironmentRoot: Integer;
begin
  if IsAdminInstallMode then
    Result := HKEY_LOCAL_MACHINE
  else
    Result := HKEY_CURRENT_USER;
end;

function EnvironmentKey(Param: String): String;
begin
  if IsAdminInstallMode then
    Result := 'SYSTEM\CurrentControlSet\Control\Session Manager\Environment'
  else
    Result := 'Environment';
end;

// Whether the folder Param, a constant such as {app}, is missing from the PATH.
function NeedsAddPath(Param: String): Boolean;
var
  Path: String;
begin
  if not RegQueryStringValue(EnvironmentRoot, EnvironmentKey(''), 'Path', Path) then
    Path := '';
  Result := Pos(';' + Uppercase(ExpandConstant(Param)) + ';', ';' + Uppercase(Path) + ';') = 0;
end;

// Takes the MCP server out of the client Client (claude or codex) when the installation
// registered it there, with Command telling how to do it by hand. The uninstaller runs as the
// account that started it, as an administrator for an installation for all users, and Inno
// Setup cannot run anything as the original user then: when the server was registered for
// another account, the user is told how to take it out there.
procedure UnregisterMcp(Client, Name, Command: String);
var
  ResultCode: Integer;
begin
  if not RegValueExists(EnvironmentRoot, '{#McpKey}', Client) then
    exit;
  if Exec(ExpandConstant('{app}\scantailor-mcp.exe'), '--unregister ' + Client, '', SW_HIDE,
      ewWaitUntilTerminated, ResultCode) and (ResultCode = 0) then
    exit;
  Log(Format('Removing the MCP server from %s failed (%d)', [Name, ResultCode]));
  if IsAdminInstallMode and not UninstallSilent then
    MsgBox(FmtMessage(CustomMessage('UnregisterFailed'), [Name, Command]), mbInformation, MB_OK);
end;

// Takes the MCP server out of its clients before the files go, and the installation folder out
// of the PATH again after.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Dir, Path: String;
  P: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    UnregisterMcp('claude', 'Claude Code', 'claude mcp remove --scope user scantailor');
    UnregisterMcp('codex', 'Codex', 'codex mcp remove scantailor');
    exit;
  end;
  if CurUninstallStep <> usPostUninstall then
    exit;
  if not RegQueryStringValue(EnvironmentRoot, EnvironmentKey(''), 'Path', Path) then
    exit;
  Dir := ExpandConstant('{app}');
  // Between semicolons, so that only whole entries match.
  Path := ';' + Path + ';';
  P := Pos(';' + Uppercase(Dir) + ';', Uppercase(Path));
  if P = 0 then
    exit;
  // The folder and the semicolon before it.
  Delete(Path, P, Length(Dir) + 1);
  Path := Copy(Path, 2, Length(Path) - 2);
  if Path = '' then
    RegDeleteValue(EnvironmentRoot, EnvironmentKey(''), 'Path')
  else
    RegWriteExpandStringValue(EnvironmentRoot, EnvironmentKey(''), 'Path', Path);
end;

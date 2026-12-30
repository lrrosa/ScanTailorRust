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
; The AI applications that HasClient looks for, a bit each.
#define HasClaudeDesktop 1
#define HasClaude 2
#define HasCodex 4
#define HasVsCode 8
#define HasCursor 16
#define HasLmStudio 32
#define HasGemini 64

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
english.Mcp=Let the AI applications of this computer use ScanTailor Rust (MCP server):
english.RegisterClaudeDesktop=Claude Desktop (at the end, Claude opens to install the extension)
english.RegisterFailed=The MCP server could not be registered in %1. You can try again later with:%n%n"%2" --register %3
english.UnregisterFailed=The MCP server could not be removed from %1 for this account. If it was registered for another account, remove it there with:%n%n%2
english.UnregisterFileFailed=The MCP server could not be removed from %1 for this account. If it was registered for another account, take "scantailor" out of this file there:%n%n%2
brazilianportuguese.Mcp=Permitir que as IAs deste computador usem o ScanTailor Rust (servidor MCP):
brazilianportuguese.RegisterClaudeDesktop=Claude Desktop (no fim, o Claude abre para instalar a extensão)
brazilianportuguese.RegisterFailed=Falha ao registrar o servidor MCP no %1. Para tentar de novo depois, use:%n%n"%2" --register %3
brazilianportuguese.UnregisterFailed=Falha ao remover o servidor MCP do %1 nesta conta. Se ele foi registrado em outra conta, remova-o nela com:%n%n%2
brazilianportuguese.UnregisterFileFailed=Falha ao remover o servidor MCP do %1 nesta conta. Se ele foi registrado em outra conta, tire nela "scantailor" deste arquivo:%n%n%2

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "{cm:AddToPath}"; GroupDescription: "{cm:CommandLine}"; Flags: unchecked
; Only the applications found on this computer are offered (HasClient). See RegisterMcp below; the
; uninstaller takes the registrations out again (UnregisterMcp).
Name: "registerclaudedesktop"; Description: "{cm:RegisterClaudeDesktop}"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasClaudeDesktop})
Name: "registerclaude"; Description: "Claude Code"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasClaude})
Name: "registercodex"; Description: "Codex (OpenAI)"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasCodex})
Name: "registervscode"; Description: "VS Code (GitHub Copilot)"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasVsCode})
Name: "registercursor"; Description: "Cursor"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasCursor})
Name: "registerlmstudio"; Description: "LM Studio"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasLmStudio})
Name: "registergemini"; Description: "Gemini CLI"; GroupDescription: "{cm:Mcp}"; Flags: unchecked; Check: HasClient({#HasGemini})

[Files]
Source: "{#BinDir}\scantailor-gui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\scantailor-cli.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#BinDir}\scantailor-mcp.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\..\NOTICE-ScanTailor.txt"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\AI-GUIDE.md"; DestDir: "{app}"; Flags: ignoreversion

[UninstallDelete]
; The programs an update renamed because they were running (see MoveProgramAside below).
Type: files; Name: "{app}\*.update-old*"

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; The PATH of the user, or of the system for an installation for all users (HKA).
Root: HKA; Subkey: "{code:EnvironmentKey}"; ValueType: expandsz; ValueName: "Path"; ValueData: "{olddata};{app}"; Tasks: addtopath; Check: NeedsAddPath('{app}')
; The clients the MCP server was registered in, for the uninstaller (UnregisterMcp). Not Claude
; Desktop, whose extension has a server of its own.
Root: HKA; Subkey: "{#AppKey}"; Flags: uninsdeletekeyifempty; Tasks: registerclaude or registercodex or registervscode or registercursor or registerlmstudio or registergemini
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "claude"; ValueData: 1; Flags: uninsdeletekey; Tasks: registerclaude
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "codex"; ValueData: 1; Flags: uninsdeletekey; Tasks: registercodex
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "vscode"; ValueData: 1; Flags: uninsdeletekey; Tasks: registervscode
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "cursor"; ValueData: 1; Flags: uninsdeletekey; Tasks: registercursor
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "lmstudio"; ValueData: 1; Flags: uninsdeletekey; Tasks: registerlmstudio
Root: HKA; Subkey: "{#McpKey}"; ValueType: dword; ValueName: "gemini"; ValueData: 1; Flags: uninsdeletekey; Tasks: registergemini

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

// A program of the installation that is running cannot be overwritten, and the Restart Manager
// cannot close all of them: the MCP server, started by Claude Code or Codex, has no window, and
// an update waited for it half a minute, then stopped (silently, with /SUPPRESSMSGBOXES). But a
// running program can be renamed, as the application does when it updates a folder
// (crates/gui/src/update.rs). So before Setup looks for the files in use, each program is
// renamed <name>.update-old (or .update-old-1…) and a copy of it put back in its place, which the
// installation replaces like any file and restores when it is rolled back. The renamed file is
// deleted at once when nothing runs it, else by a later update or by the uninstaller: the
// program that runs keeps it until it ends.
const
  OldSuffix = '.update-old';

// Deletes the renamed programs of earlier updates that no longer run.
procedure DeleteOldPrograms;
var
  Dir: String;
  Rec: TFindRec;
begin
  Dir := ExpandConstant('{app}\');
  if FindFirst(Dir + '*' + OldSuffix + '*', Rec) then
    try
      repeat
        if (Rec.Attributes and FILE_ATTRIBUTE_DIRECTORY) = 0 then
          DeleteFile(Dir + Rec.Name);
      until not FindNext(Rec);
    finally
      FindClose(Rec);
    end;
end;

// Renames the program Name of the installation aside, with a copy of it in its place.
procedure MoveProgramAside(Name: String);
var
  Path, Old: String;
  N: Integer;
begin
  Path := ExpandConstant('{app}\') + Name;
  if not FileExists(Path) then
    exit;
  Old := Path + OldSuffix;
  N := 0;
  while FileExists(Old) do
  begin
    N := N + 1;
    Old := Path + OldSuffix + '-' + IntToStr(N);
  end;
  if not RenameFile(Path, Old) then
  begin
    Log(Format('Cannot rename %s to %s', [Path, Old]));
    exit;
  end;
  if not CopyFile(Old, Path, True) then
  begin
    Log(Format('Cannot copy %s to %s', [Old, Path]));
    DeleteFile(Path);
    RenameFile(Old, Path);
  end
  else if not DeleteFile(Old) then
    Log(Format('%s is running: renamed %s', [Name, ExtractFileName(Old)]));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  // Nothing to do for a first installation.
  if not DirExists(ExpandConstant('{app}')) then
    exit;
  DeleteOldPrograms;
  MoveProgramAside('scantailor-gui.exe');
  MoveProgramAside('scantailor-cli.exe');
  MoveProgramAside('scantailor-mcp.exe');
end;

var
  // What HasClient found, once it looked.
  Clients: Integer;
  ClientsKnown: Boolean;
  // The command that looks for them.
  LookCommand: String;
  // Whether the tasks were shown already.
  TasksShown: Boolean;

// Has HasClient tell that Client was found when Condition, the start of a command, is met.
procedure Look(Condition: String; Client: Integer);
begin
  LookCommand := LookCommand + Format(' & (%s set /a "found|=%d" >nul)', [Condition, Client]);
end;

// Whether an AI application is on this computer: Client is its bit (see the top of this file).
// They are looked for where scantailor-mcp looks for them (crates/mcp/src/clients.rs). An
// installation for all users runs as administrator, maybe of another account, and the
// applications are in the folders of the user who ran it: so the command interpreter looks for
// them, as that user, and tells what it found in its exit code.
function HasClient(Client: Integer): Boolean;
begin
  if not ClientsKnown then
  begin
    ClientsKnown := True;
    Look('if exist "%LOCALAPPDATA%\Microsoft\WindowsApps\claude-desktop.exe"', {#HasClaudeDesktop});
    Look('if exist "%LOCALAPPDATA%\AnthropicClaude\claude.exe"', {#HasClaudeDesktop});
    Look('where /q claude &&', {#HasClaude});
    Look('if exist "%USERPROFILE%\.local\bin\claude.exe"', {#HasClaude});
    Look('if exist "%APPDATA%\npm\claude.cmd"', {#HasClaude});
    Look('where /q codex &&', {#HasCodex});
    Look('if exist "%APPDATA%\npm\codex.cmd"', {#HasCodex});
    Look('dir /s /b "%LOCALAPPDATA%\OpenAI\Codex\bin\codex.exe" >nul 2>nul &&', {#HasCodex});
    Look('if exist "%APPDATA%\Code\User\"', {#HasVsCode});
    Look('if exist "%USERPROFILE%\.cursor\"', {#HasCursor});
    Look('if exist "%USERPROFILE%\.lmstudio\"', {#HasLmStudio});
    Look('if exist "%USERPROFILE%\.gemini\settings.json"', {#HasGemini});
    if not ExecAsOriginalUser(ExpandConstant('{cmd}'),
        '/v:on /s /c "set "found=0"' + LookCommand + ' & exit !found!"', '', SW_HIDE,
        ewWaitUntilTerminated, Clients) or (Clients < 0) or (Clients > 127) then
    begin
      Log(Format('Looking for the AI applications failed (%d): all are offered', [Clients]));
      Clients := 127;
    end;
    Log(Format('AI applications found: %d', [Clients]));
  end;
  Result := (Clients and Client) <> 0;
end;

// The tasks chosen in the last installation are chosen again in an upgrade, silent or not. The
// extension of Claude Desktop is not, unless the command line asks for it: it follows the
// application by itself (crates/mcp/src/installed.rs), and each update would open Claude. Setup
// goes through this page in a silent installation too.
procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID <> wpSelectTasks) or TasksShown then
    exit;
  TasksShown := True;
  if Pos('registerclaudedesktop', Lowercase(ExpandConstant('{param:tasks|}') + ',' +
      ExpandConstant('{param:mergetasks|}'))) = 0 then
    WizardSelectTasks('!registerclaudedesktop');
end;

// Registers the MCP server in the client Client, as scantailor-mcp names it, for the user who
// ran the installer: an installation for all users runs as administrator, maybe of another
// account. A registration of this same program stays as it is: the user may have given it
// options, such as the folders it may use.
procedure RegisterMcp(Client, Name: String);
var
  Exe: String;
  ResultCode: Integer;
begin
  Exe := ExpandConstant('{app}\scantailor-mcp.exe');
  if not ExecAsOriginalUser(Exe, '--register ' + Client + ' --keep-registered', '', SW_HIDE,
      ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
  begin
    Log(Format('Registering the MCP server in %s failed (%d)', [Name, ResultCode]));
    if not WizardSilent then
      MsgBox(FmtMessage(CustomMessage('RegisterFailed'), [Name, Exe, Client]), mbInformation,
        MB_OK);
  end;
end;

procedure RegisterTask(Client, Name: String);
begin
  if WizardIsTaskSelected('register' + Client) then
    RegisterMcp(Client, Name);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
  begin
    RegisterTask('claude', 'Claude Code');
    RegisterTask('codex', 'Codex');
    RegisterTask('vscode', 'VS Code');
    RegisterTask('cursor', 'Cursor');
    RegisterTask('lmstudio', 'LM Studio');
    RegisterTask('gemini', 'Gemini CLI');
  end;
  // Claude opens over the other windows: after the last page of the installer.
  if (CurStep = ssDone) and WizardIsTaskSelected('registerclaudedesktop') then
    RegisterMcp('claude-desktop', 'Claude Desktop');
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

// Takes the MCP server out of the client Client when the installation registered it there. The
// uninstaller runs as the account that started it, as an administrator for an installation for
// all users, and Inno Setup cannot run anything as the original user then: when the server was
// registered for another account, Message tells the user to take it out there, with How: a
// command, or the file to change.
procedure UnregisterMcp(Client, Name, Message, How: String);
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
    MsgBox(FmtMessage(CustomMessage(Message), [Name, How]), mbInformation, MB_OK);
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
    UnregisterMcp('claude', 'Claude Code', 'UnregisterFailed',
      'claude mcp remove --scope user scantailor');
    UnregisterMcp('codex', 'Codex', 'UnregisterFailed', 'codex mcp remove scantailor');
    UnregisterMcp('vscode', 'VS Code', 'UnregisterFileFailed', '%APPDATA%\Code\User\mcp.json');
    UnregisterMcp('cursor', 'Cursor', 'UnregisterFileFailed', '%USERPROFILE%\.cursor\mcp.json');
    UnregisterMcp('lmstudio', 'LM Studio', 'UnregisterFileFailed',
      '%USERPROFILE%\.lmstudio\mcp.json');
    UnregisterMcp('gemini', 'Gemini CLI', 'UnregisterFileFailed',
      '%USERPROFILE%\.gemini\settings.json');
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

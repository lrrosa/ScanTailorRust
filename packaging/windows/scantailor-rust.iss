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

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "addtopath"; Description: "{cm:AddToPath}"; GroupDescription: "{cm:CommandLine}"; Flags: unchecked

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

// Takes the installation folder out of the PATH again when uninstalling.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Dir, Path: String;
  P: Integer;
begin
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

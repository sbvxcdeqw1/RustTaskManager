; ISCC /DSourceExe=<absolute exe path> [/DModuleDir=<absolute modules path>] /O<output> installer\rust-task-manager.iss
#ifndef SourceExe
  #error Pass /DSourceExe=<path to RustTaskManager.exe>
#endif

[Setup]
AppId={{82DAA097-60B5-44BB-BC58-B9449BD8241F}
AppName=RustTaskManager
AppVersion=0.1.5
AppPublisher=RustTaskManager contributors
DefaultDirName={autopf}\RustTaskManager
DisableDirPage=yes
DisableProgramGroupPage=yes
UsePreviousAppDir=no
UsePreviousTasks=no
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputBaseFilename=RustTaskManager-setup
SetupIconFile=..\shell\assets\task-manager.ico
UninstallDisplayIcon={app}\RustTaskManager.exe
WizardStyle=modern dynamic
Compression=lzma2/max
SolidCompression=yes
CloseApplications=yes
CloseApplicationsFilter=RustTaskManager.exe
RestartApplications=no

[Languages]
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
ru.ReplaceTaskManager=Заменить Диспетчер задач Windows (Ctrl+Shift+Esc)
en.ReplaceTaskManager=Replace Windows Task Manager (Ctrl+Shift+Esc)
ru.LaunchManager=Открыть RustTaskManager
en.LaunchManager=Launch RustTaskManager
ru.DefaultDirRequired=Установите RustTaskManager в папку Program Files\RustTaskManager.
en.DefaultDirRequired=Install RustTaskManager in Program Files\RustTaskManager.
ru.ReplacementFailed=RustTaskManager установлен. Windows сохранила прежний способ запуска Диспетчера задач. Проверьте параметр замены в настройках RustTaskManager.
en.ReplacementFailed=RustTaskManager is installed. Windows kept its previous Task Manager setting. Check the replacement option in RustTaskManager settings.
ru.RestoreFailed=Установщик не смог восстановить запуск Диспетчера задач Windows. Перед удалением отключите замену в настройках RustTaskManager.
en.RestoreFailed=Setup could not restore Windows Task Manager. Turn off the replacement in RustTaskManager before uninstalling.

[Tasks]
Name: "replace"; Description: "{cm:ReplaceTaskManager}"

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "RustTaskManager.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"
#ifdef ModuleDir
Source: "{#ModuleDir}\IntelMSR.bin"; DestDir: "{app}\modules"; Flags: ignoreversion
Source: "{#ModuleDir}\COPYING.PawnIO.Modules.txt"; DestDir: "{app}\modules"
Source: "{#ModuleDir}\IntelMSR-source.txt"; DestDir: "{app}\modules"
#endif

[Icons]
Name: "{autoprograms}\RustTaskManager"; Filename: "{app}\RustTaskManager.exe"

[Run]
Filename: "{app}\RustTaskManager.exe"; Description: "{cm:LaunchManager}"; Flags: postinstall nowait skipifsilent runasoriginaluser

[Code]
const
  TaskManagerKey = 'SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe';

function ManagerPath: String;
begin
  Result := ExpandConstant('{autopf}\RustTaskManager\RustTaskManager.exe');
end;

function OwnsReplacement: Boolean;
var
  Command: String;
begin
  Result := RegQueryStringValue(HKLM64, TaskManagerKey, 'Debugger', Command)
    and (Command = '"' + ManagerPath + '"');
end;

procedure InitializeWizard;
begin
  if FileExists(ManagerPath) then
    if not OwnsReplacement then
      WizardSelectTasks('');
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if CompareText(ExpandConstant('{app}'), ExpandConstant('{autopf}\RustTaskManager')) <> 0 then
    Result := CustomMessage('DefaultDirRequired');
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Arg: String;
  Status: Integer;
begin
  if CurStep <> ssPostInstall then
    Exit;
  if WizardIsTaskSelected('replace') then
    Arg := '--enable-task-manager'
  else
    Arg := '--restore-task-manager';
  if not Exec(ManagerPath, Arg, ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, Status)
    or (Status <> 0) then
    SuppressibleMsgBox(CustomMessage('ReplacementFailed'), mbError, MB_OK, IDOK);
end;

procedure CurUninstallStepChanged(Step: TUninstallStep);
begin
  if (Step = usUninstall) and OwnsReplacement then
    if not RegDeleteValue(HKLM64, TaskManagerKey, 'Debugger') then
      RaiseException(CustomMessage('RestoreFailed'));
end;

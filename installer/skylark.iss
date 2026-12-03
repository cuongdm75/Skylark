; Skylark Windows Installer (Inno Setup 6.7.4 or later).
;
;   iscc /DMyAppVersion=0.0.1 /DSourceExe=..\target\release\arke.exe /DSourceRclone=..\dist\rclone.exe /O..\dist installer\skylark.iss
;
; Installs per-user by default (%LOCALAPPDATA%\Programs\Skylark, no UAC prompt),
; with an option to install for all users. Uninstalling runs Skylark's built-in
; cleanup and defensively removes any leftover HKCU folder-handler keys so
; Windows Explorer never hits "Class not registered".

#if Ver < EncodeVer(6,7,4)
  #error Inno Setup 6.7.4 or later is required
#endif

#ifndef MyAppVersion
  #define MyAppVersion "0.0.1"
#endif
#ifndef OutputName
  #define OutputName "Skylark-" + MyAppVersion + "-windows-x64-setup"
#endif
#ifndef SourceExe
  #error Pass /DSourceExe=<path to Skylark.exe or arke.exe>
#endif
#ifndef SourceRclone
  #error Pass /DSourceRclone=<path to verified rclone.exe>
#endif
#ifndef WizardMode
  #define WizardMode "dynamic"
#endif

[Setup]
AppId={{B4E7C1A2-8D93-4F6B-9E12-7A3C5D8F1E40}
AppName=Skylark
AppVersion={#MyAppVersion}
AppVerName=Skylark {#MyAppVersion}
AppPublisher=Skylark contributors
AppPublisherURL=https://github.com/cuongdm75/Skylark
AppSupportURL=https://github.com/cuongdm75/Skylark/issues
AppUpdatesURL=https://github.com/cuongdm75/Skylark/releases
VersionInfoVersion={#Copy(MyAppVersion, 1, Pos("-", MyAppVersion + "-") - 1)}
VersionInfoProductName=Skylark
VersionInfoDescription=Skylark — Unified Cloud File Explorer for Windows
DefaultDirName={autopf}\Skylark
DisableProgramGroupPage=yes
DisableReadyPage=yes
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputBaseFilename={#OutputName}
SetupIconFile=..\crates\app\assets\brand\arke.ico
UninstallDisplayIcon={app}\Skylark.exe
UninstallDisplayName=Skylark
WizardStyle=modern {#WizardMode}
WizardSizePercent=100
WizardImageFile=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFile=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageFileDynamicDark=wizard-100.bmp,wizard-125.bmp,wizard-150.bmp,wizard-175.bmp,wizard-200.bmp
WizardSmallImageFileDynamicDark=wizard-small-100.bmp,wizard-small-125.bmp,wizard-small-150.bmp,wizard-small-175.bmp,wizard-small-200.bmp
WizardImageAlphaFormat=defined
WizardImageStretch=no
WizardImageBackColor=$fbfbfb
WizardImageBackColorDynamicDark=$272727
Compression=lzma2/max
SolidCompression=yes
CloseApplications=force
CloseApplicationsFilter=Skylark.exe,rclone.exe
RestartApplications=no

#define ZhTw FileExists(CompilerPath + "Languages\ChineseTraditional.isl")
#define ZhCn FileExists(CompilerPath + "Languages\ChineseSimplified.isl")

[Languages]
Name: "en"; MessagesFile: "compiler:Default.isl"
#if ZhTw
Name: "zhtw"; MessagesFile: "compiler:Languages\ChineseTraditional.isl"
#endif
#if ZhCn
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"
#endif

[Messages]
en.SelectTasksLabel2=Select the additional tasks you would like Setup to perform while installing [name], then click Install.

[CustomMessages]
en.KeepSettings=Keep your Skylark settings, cloud accounts, and workspaces for next time?
#if ZhTw
zhtw.KeepSettings=要保留 Skylark 的設定、雲端帳號與工作區，下次安裝時繼續使用嗎？
#endif
#if ZhCn
zhcn.KeepSettings=要保留 Skylark 的设置、云端账号和工作区，下次安装时继续使用吗？
#endif

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceExe}"; DestDir: "{app}"; DestName: "Skylark.exe"; Flags: ignoreversion
Source: "{#SourceRclone}"; DestDir: "{app}"; DestName: "rclone.exe"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Skylark"; Filename: "{app}\Skylark.exe"; AppUserModelID: "Koimsurai.Arke"
Name: "{autodesktop}\Skylark"; Filename: "{app}\Skylark.exe"; AppUserModelID: "Koimsurai.Arke"; Tasks: desktopicon

[Run]
Filename: "{app}\Skylark.exe"; Description: "{cm:LaunchProgram,Skylark}"; Flags: nowait postinstall skipifsilent runasoriginaluser

[UninstallDelete]
Type: files; Name: "{app}\Skylark.exe"
Type: files; Name: "{app}\rclone.exe"

[Code]
const
  SKYLARK_CLSID = '{8F3B6C21-4E7A-4D2B-9C5E-A1D04F7E3340}';

var
  KeepSettings: Boolean;

function HasParam(Name: String): Boolean;
begin
  Result := Pos(Uppercase(Name), Uppercase(GetCmdTail)) > 0;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpSelectTasks then
    WizardForm.NextButton.Caption := SetupMessage(msgButtonInstall);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\Skylark.exe')) then
  begin
    Exec(ExpandConstant('{app}\Skylark.exe'), '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
  end;
end;

{ Defensively remove Skylark/Arke HKCU folder-handler takeover keys so Windows Explorer
  never throws "Class not registered" after uninstall. }
procedure CleanupFolderHandlerKeys;
var
  DelegateVal, CmdVal: String;
  ClsidKey, FolderOpenKey: String;
begin
  ClsidKey := 'Software\Classes\CLSID\' + SKYLARK_CLSID;
  if RegKeyExists(HKCU, ClsidKey) then
    RegDeleteKeyIncludingSubkeys(HKCU, ClsidKey);

  FolderOpenKey := 'Software\Classes\Folder\shell\open\command';
  if RegKeyExists(HKCU, FolderOpenKey) then
  begin
    DelegateVal := '';
    CmdVal := '';
    RegQueryStringValue(HKCU, FolderOpenKey, 'DelegateExecute', DelegateVal);
    RegQueryStringValue(HKCU, FolderOpenKey, '', CmdVal);
    if (CompareText(DelegateVal, SKYLARK_CLSID) = 0) or
       (Pos('SKYLARK.EXE', Uppercase(CmdVal)) > 0) then
    begin
      RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Folder');
    end;
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Params: String;
  Code, I: Integer;
begin
  if CurUninstallStep = usUninstall then
  begin
    if HasParam('/KEEPSETTINGS') then
      KeepSettings := True
    else if HasParam('/REMOVESETTINGS') then
      KeepSettings := False
    else if UninstallSilent then
      KeepSettings := True
    else
      KeepSettings := MsgBox(CustomMessage('KeepSettings'), mbConfirmation, MB_YESNO) = IDYES;

    Params := '--uninstall --quiet';
    if KeepSettings then
      Params := Params + ' --keep-settings';
    if FileExists(ExpandConstant('{app}\Skylark.exe')) then
      Exec(ExpandConstant('{app}\Skylark.exe'), Params, '', SW_HIDE, ewWaitUntilTerminated, Code);

    CleanupFolderHandlerKeys;

    for I := 1 to 30 do
    begin
      if not FileExists(ExpandConstant('{app}\Skylark.exe')) then
        Break;
      if DeleteFile(ExpandConstant('{app}\Skylark.exe')) then
        Break;
      Sleep(500);
    end;
  end;
end;

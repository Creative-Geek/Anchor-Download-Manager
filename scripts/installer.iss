; Anchor installer.
;
; Build with:
;   & "C:\Program Files\Inno Setup 7\ISCC.exe" scripts\installer.iss
;
; Run scripts\package.ps1 first so dist\anchor holds the current app, host, Qt runtime and
; Visual C++ runtime, and dist\guide plus dist\anchor-extension hold the web guide and the
; pre-extracted browser extension.

#define MyAppName "Anchor"
#ifndef MyAppVersion
#define MyAppVersion "0.2.5"
#endif
#define MyAppPublisher "Anchor"
#define MyAppExeName "anchor.exe"

[Setup]
AppId={{17BF4F85-8CC4-4EF4-9AD0-5A80AEC7503E}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion} beta
AppPublisher={#MyAppPublisher}
VersionInfoVersion={#MyAppVersion}.0
VersionInfoProductVersion={#MyAppVersion}.0
VersionInfoTextVersion={#MyAppVersion} beta
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=Anchor Download Manager installer
VersionInfoProductName={#MyAppName}
DefaultDirName={localappdata}\Programs\Anchor
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
AllowNoIcons=yes
PrivilegesRequired=lowest
OutputDir=..\dist
OutputBaseFilename=AnchorSetup-{#MyAppVersion}
SetupIconFile=..\qt-app\assets\brand\anchor.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName} {#MyAppVersion} beta
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
ArchitecturesInstallIn64BitMode=x64compatible
; ADR-0093: no MinVersion and no ArchitecturesAllowed. Both refuse before any script runs, so
; neither can offer a choice. InitializeSetup warns and lets the tester continue.
LicenseFile=legal\LICENSE-NOTICE.txt
SetupLogging=yes
CloseApplications=yes
RestartApplications=no
UsePreviousAppDir=yes
UsePreviousTasks=yes
ChangesAssociations=no
ChangesEnvironment=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Messages]
; The first question is the uninstall itself. The keep-settings question comes after it, at the
; end of the uninstall; a quick Enter there keeps the data.
ConfirmUninstall=Do you want to uninstall %1?%n%nYour downloaded files will not be removed.

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "..\dist\anchor\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\dist\anchor-extension\*"; DestDir: "{app}\anchor-extension"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\dist\guide\*"; DestDir: "{app}\guide"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\{#MyAppExeName}"; AppUserModelID: "Anchor.DownloadManager"
Name: "{autoprograms}\{#MyAppName} Quick Start"; Filename: "{app}\guide\index.html"; IconFilename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon; IconFilename: "{app}\{#MyAppExeName}"; AppUserModelID: "Anchor.DownloadManager"
Name: "{autoprograms}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"

[Registry]
; The host writes these itself during --register-nm, but the installer owns them so the
; uninstaller removes every one. Edge is registered here because the host writes it too.
Root: HKCU; Subkey: "Software\Google\Chrome\NativeMessagingHosts\com.anchor.host"; ValueType: string; ValueName: ""; ValueData: "{localappdata}\anchor\com.anchor.host.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Microsoft\Edge\NativeMessagingHosts\com.anchor.host"; ValueType: string; ValueName: ""; ValueData: "{localappdata}\anchor\com.anchor.host.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.anchor.host"; ValueType: string; ValueName: ""; ValueData: "{localappdata}\anchor\com.anchor.host.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Chromium\NativeMessagingHosts\com.anchor.host"; ValueType: string; ValueName: ""; ValueData: "{localappdata}\anchor\com.anchor.host.json"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Mozilla\NativeMessagingHosts\com.anchor.host"; ValueType: string; ValueName: ""; ValueData: "{localappdata}\anchor\com.anchor.host.firefox.json"; Flags: uninsdeletekey

[Run]
Filename: "{app}\guide\index.html"; Description: "Open the quick-start guide"; Flags: postinstall shellexec nowait skipifsilent
Filename: "{app}\{#MyAppExeName}"; Description: "Launch {#MyAppName}"; Flags: postinstall nowait skipifsilent

[Code]
function InitializeSetup(): Boolean;
var
  Version: TWindowsVersion;
  Details: String;
  Supported: Boolean;
begin
  { ADR-0093: a warning, not a gate. The check sits in the script because the loader's own
    MinVersion/ArchitecturesAllowed refusals happen before any script runs and cannot offer a
    choice. The message names the machine: the old refusal named nothing, which is what made a
    capable Windows 10 look like a broken one. }
  GetWindowsVersionEx(Version);
  if (Version.Major = 10) and (Version.Build >= 22000) then
    Details := Format('Windows 11 build %d', [Version.Build])
  else if Version.Major = 10 then
    Details := Format('Windows 10 build %d', [Version.Build])
  else
    Details := Format('Windows %d.%d build %d', [Version.Major, Version.Minor, Version.Build]);
  if IsWin64 then
    Details := Details + ', 64-bit'
  else
    Details := Details + ', 32-bit';

  Supported := IsWin64 and ((Version.Major > 10) or
    ((Version.Major = 10) and (Version.Build >= 17763)));
  Log('Setup: ' + Details);

  Result := True;
  if not Supported then
    Result := MsgBox('Anchor is built for 64-bit Windows 10 (1809) or later.' + #13#10 +
      'This PC reports ' + Details + '.' + #13#10 + #13#10 +
      'It may not start. Continue anyway?',
      mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES;
end;

procedure KillAnchor;
var
  ResultCode: Integer;
begin
  Exec('taskkill.exe', '/IM anchor.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/IM anchor-host.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  { The app lives in the tray and the host is a background process; both lock the files.
    A download in flight resumes from its checkpoint, so force-closing here is safe. }
  KillAnchor;
  Result := '';
end;

procedure SetGuidePath;
var
  GuidePath: String;
  Lines: TArrayOfString;
  ExtensionPath: String;
  I: Integer;
  Changed: Boolean;
begin
  { P-37 / ADR-0089: the guide must name the real extension folder, wherever the user installed
    Anchor. Replace the placeholder in the installed HTML; no %LOCALAPPDATA% guess. }
  GuidePath := ExpandConstant('{app}\guide\index.html');
  if not FileExists(GuidePath) then
    exit;
  if not LoadStringsFromFile(GuidePath, Lines) then
    exit;

  ExtensionPath := ExpandConstant('{app}\anchor-extension');
  StringChangeEx(ExtensionPath, '&', '&amp;', True);
  StringChangeEx(ExtensionPath, '<', '&lt;', True);
  StringChangeEx(ExtensionPath, '>', '&gt;', True);

  Changed := False;
  for I := 0 to GetArrayLength(Lines) - 1 do
  begin
    if StringChangeEx(Lines[I], '__ANCHOR_EXTENSION_PATH__', ExtensionPath, True) > 0 then
      Changed := True;
  end;

  if Changed then
    SaveStringsToUTF8FileWithoutBOM(GuidePath, Lines, False);
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  ResultCode: Integer;
begin
  if CurStep = ssPostInstall then
  begin
    SetGuidePath;
    if not Exec(ExpandConstant('{app}\anchor-host.exe'), '--register-nm', '',
      SW_HIDE, ewWaitUntilTerminated, ResultCode) or (ResultCode <> 0) then
      MsgBox('Browser integration could not be registered automatically.' + #13#10 +
        'Open Anchor and use Settings > Integration to register it.',
        mbInformation, MB_OK);

    { The updater launches this setup with /RELAUNCH. Reopen Anchor after a successful install;
      on a manual install the postinstall checkbox still does it. }
    if Pos(' /RELAUNCH', ' ' + Uppercase(GetCmdTail)) > 0 then
      Exec(ExpandConstant('{app}\anchor.exe'), '', '', SW_SHOWNORMAL, ewNoWait, ResultCode);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    { The uninstaller's own confirmation already asked whether to uninstall. This is the second
      question, and it is phrased as "keep": Enter or Yes keeps the settings, only an explicit No
      removes them. }
    if not UninstallSilent then
    begin
      if MsgBox('Keep your Anchor settings and download history?' + #13#10 +
          'Downloaded files are never removed.',
          mbConfirmation, MB_YESNO or MB_DEFBUTTON1) = IDNO then
        DelTree(ExpandConstant('{localappdata}\anchor'), True, True, True);
    end;
  end;
end;

function InitializeUninstall(): Boolean;
begin
  Result := True;
  KillAnchor;
end;

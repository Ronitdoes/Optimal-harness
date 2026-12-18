#if Ver != EncodeVer(7, 1, 1)
  #error This installer requires Inno Setup 7.1.1.
#endif

#define AppMutexName "Local\Optimal.InstalledApp.B4A38F42"
#define SetupMutexName "Local\Optimal.Installer.B4A38F42"
#define ReleaseDir "{app}\releases\" + OptVersion + "-" + OptPayloadId

[Setup]
AppId={{B4A38F42-B499-41C8-AED5-DF1481961107}
AppName=Optimal
AppVersion={#OptVersion}
AppPublisher=Optimal
VersionInfoVersion={#OptNumericVersion}
DefaultDirName={localappdata}\Programs\Optimal
DefaultGroupName=Optimal
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableStartupPrompt=yes
PrivilegesRequired=lowest
SetupArchitecture=x64
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.26100
AppMutex={#AppMutexName}
SetupMutex={#SetupMutexName}
CloseApplications=no
RestartApplications=no
OutputBaseFilename=optimal-{#OptVersion}-windows-x64-setup
OutputDir=..\target\installer
SetupIconFile=..\apps\desktop\assets\theta.ico
Compression=lzma2
SolidCompression=yes

[Messages]
SetupAppRunningError=Close the installed Optimal windows and run optimal.exe service-stop from the installed release directory. Click OK to check again, or Cancel to exit.
UninstallAppRunningError=Close the installed Optimal windows and run optimal.exe service-stop from the installed release directory. Click OK to check again, or Cancel to exit.

[Files]
Source: "{#OptCliPath}"; Flags: dontcopy
Source: "{#OptDesktopPath}"; Flags: dontcopy
Source: "{tmp}\optimal.exe"; DestDir: "{#ReleaseDir}"; ExternalSize: {#FileSize(OptCliPath)}; Flags: external ignoreversion
Source: "{tmp}\optimal-desktop.exe"; DestDir: "{#ReleaseDir}"; ExternalSize: {#FileSize(OptDesktopPath)}; Flags: external ignoreversion
Source: "..\apps\desktop\assets\fonts\OFL-IBM-Plex.txt"; DestDir: "{app}\licenses"; DestName: "OFL-IBM-Plex.txt"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Optimal"; Filename: "{#ReleaseDir}\optimal-desktop.exe"; WorkingDir: "{#ReleaseDir}"; Check: VerifyPayload

[Code]
const
  AppIsRunning = 'Close the installed Optimal windows and run optimal.exe service-stop from the installed release directory.';
  VerificationFailed = 'The new Optimal binaries failed verification. Run Setup again with a verified installer.';

var
  ActivationFailed: Boolean;

function PayloadMatches(const Directory: String): Boolean;
begin
  Result := False;
  try
    Result := (CompareText(GetSHA256OfFile(Directory + '\optimal.exe'), '{#OptCliHash}') = 0) and
              (CompareText(GetSHA256OfFile(Directory + '\optimal-desktop.exe'), '{#OptDesktopHash}') = 0);
  except
    Log(GetExceptionMessage);
  end;
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  Result := '';
  if CheckForMutexes('{#AppMutexName}') then begin
    Result := AppIsRunning;
    Exit;
  end;
  try
    ExtractTemporaryFile('optimal.exe');
    ExtractTemporaryFile('optimal-desktop.exe');
    if not PayloadMatches(ExpandConstant('{tmp}')) then
      Result := VerificationFailed;
  except
    Log(GetExceptionMessage);
    Result := VerificationFailed;
  end;
end;

function VerifyPayload: Boolean;
begin
  Result := PayloadMatches(ExpandConstant('{#ReleaseDir}'));
  if not Result then begin
    ActivationFailed := True;
    SuppressibleMsgBox(VerificationFailed, mbError, MB_OK, IDOK);
  end;
end;

function GetCustomSetupExitCode: Integer;
begin
  Result := 0;
  if ActivationFailed then
    Result := 10;
end;

function InitializeUninstall: Boolean;
begin
  Result := False;
  if CheckForMutexes('{#SetupMutexName}') then begin
    SuppressibleMsgBox('Close Optimal Setup before uninstalling.', mbError, MB_OK, IDOK);
    Exit;
  end;
  CreateMutex('{#SetupMutexName}');
  if CheckForMutexes('{#AppMutexName}') then begin
    SuppressibleMsgBox(AppIsRunning, mbError, MB_OK, IDOK);
    Exit;
  end;
  Result := True;
end;

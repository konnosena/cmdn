Unicode true
RequestExecutionLevel user
SetCompressor /SOLID lzma

!include MUI2.nsh
!include LogicLib.nsh
!include x64.nsh
!define SCRIPT_DIR "${__FILEDIR__}"
!ifndef APP_NAME
  !define APP_NAME "cmdn"
!endif
!define APP_PATHS "Software\Microsoft\Windows\CurrentVersion\App Paths\${APP_NAME}.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_NAME}"
!define WEBVIEW2_KEY "Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
!define PACKAGE_DIR "setup-${ARCH}-${BUILD}"
!define APP_DIR "$INSTDIR\${PACKAGE_DIR}"

Name "${APP_NAME} ${VERSION}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=1033 "FileDescription" "cmdn Setup"
VIAddVersionKey /LANG=1033 "ProductName" "cmdn"
VIAddVersionKey /LANG=1033 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=1033 "LegalCopyright" ""

!define MUI_ICON "${SCRIPT_DIR}\..\src\cmdn.ico"
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Japanese"

LangString WebViewError ${LANG_ENGLISH} "Install Microsoft Edge WebView2 Runtime, then run Setup again."
LangString WebViewError ${LANG_JAPANESE} "Microsoft Edge WebView2 Runtime をインストールしてから、セットアップをやり直してください。"
LangString SetupError ${LANG_ENGLISH} "Setup could not complete the installation."
LangString SetupError ${LANG_JAPANESE} "インストールを完了できませんでした。"
LangString RemoveError ${LANG_ENGLISH} "Exit cmdn from the system tray before uninstalling."
LangString RemoveError ${LANG_JAPANESE} "タスクトレイからcmdnを終了してからアンインストールしてください。"

!macro RunPowerShellFile script
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "${SCRIPT_DIR}\${script}"
  ; Keep the NSIS plug-in DLLs out of PowerShell's assembly search path.
  SetOutPath "$SYSDIR"
  System::Call 'Kernel32::SetEnvironmentVariableW(w "CMDN_SETUP_SCRIPT", w "$PLUGINSDIR\${script}") i.r0'
  nsExec::ExecToStack '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "& ([scriptblock]::Create([IO.File]::ReadAllText($$env:CMDN_SETUP_SCRIPT)))"'
  Pop $0
  Pop $1
  DetailPrint "$1"
!macroend

!macro UpdateUserPath remove
  System::Call 'Kernel32::SetEnvironmentVariableW(w "CMDN_LAUNCHER_DIRECTORY", w "$INSTDIR\bin") i.r0'
  System::Call 'Kernel32::SetEnvironmentVariableW(w "CMDN_REMOVE_LAUNCHER", w "${remove}") i.r0'
  !insertmacro RunPowerShellFile "user-path.ps1"
!macroend

Function .onInit
  SetShellVarContext current
!if "${ARCH}" == "arm64"
  ${IfNot} ${IsNativeARM64}
!else
  ${IfNot} ${RunningX64}
!endif
    SetErrorLevel 1
    Abort
  ${EndIf}
  SetRegView 64
FunctionEnd

Section "Install"
  SetRegView 32
  ReadRegStr $0 HKCU "${WEBVIEW2_KEY}" "pv"
  ReadRegStr $1 HKLM "${WEBVIEW2_KEY}" "pv"
  SetRegView 64
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    ${If} $1 == ""
    ${OrIf} $1 == "0.0.0.0"
      !insertmacro RunPowerShellFile "install-webview2.ps1"
      ${If} $0 != "0"
        MessageBox MB_OK|MB_ICONSTOP "$(WebViewError)" /SD IDOK
        SetErrorLevel 1
        Abort
      ${EndIf}
    ${EndIf}
  ${EndIf}

  IfFileExists "${APP_DIR}\build-id" register
  ClearErrors
  SetOutPath "${APP_DIR}"
  File "${PAYLOAD}\cmdn.exe"
  File "${PAYLOAD}\conpty.dll"
  File "${PAYLOAD}\OpenConsole.exe"
  File "${PAYLOAD}\ConPTY-LICENSE.txt"
  IfErrors setup_error
  File "${PAYLOAD}\build-id"
  IfErrors setup_error

  register:
  !insertmacro UpdateUserPath "0"
  StrCmp $0 "0" 0 setup_error
  ClearErrors
  SetOutPath "$INSTDIR\bin"
  FileOpen $0 "$INSTDIR\bin\${APP_NAME}.cmd.new" w
  IfErrors setup_error
  FileWrite $0 '@echo off$\r$\nsetlocal DisableDelayedExpansion$\r$\nstart "" "%~dp0..\${PACKAGE_DIR}\cmdn.exe" %*$\r$\n'
  FileClose $0
  IfErrors setup_error
  System::Call 'Kernel32::MoveFileExW(w "$INSTDIR\bin\${APP_NAME}.cmd.new", w "$INSTDIR\bin\${APP_NAME}.cmd", i 9) i.r0'
  StrCmp $0 "1" 0 setup_error
  WriteRegStr HKCU "${APP_PATHS}" "" "${APP_DIR}\cmdn.exe"

  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  SetOutPath "$PROFILE"
  CreateShortCut "$SMPROGRAMS\${APP_NAME}.lnk" "${APP_DIR}\cmdn.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "${APP_DIR}\cmdn.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  IfErrors setup_error
  Goto installed

  setup_error:
  MessageBox MB_OK|MB_ICONSTOP "$(SetupError)" /SD IDOK
  SetErrorLevel 1
  Abort
  installed:
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  SetRegView 64
  IfFileExists "${APP_DIR}\cmdn.exe" 0 remove_registration
  ClearErrors
  Delete "${APP_DIR}\cmdn.exe"
  IfErrors 0 remove_registration
  MessageBox MB_OK|MB_ICONSTOP "$(RemoveError)" /SD IDOK
  SetErrorLevel 1
  Abort

  remove_registration:
  ReadRegStr $0 HKCU "${APP_PATHS}" ""
  ${If} $0 == "${APP_DIR}\cmdn.exe"
    !insertmacro UpdateUserPath "1"
    ${If} $0 != "0"
      SetErrorLevel 1
      Abort
    ${EndIf}
    DeleteRegKey HKCU "${APP_PATHS}"
    Delete "$INSTDIR\bin\${APP_NAME}.cmd"
    RMDir "$INSTDIR\bin"
  ${EndIf}
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"
  Delete "${APP_DIR}\conpty.dll"
  Delete "${APP_DIR}\OpenConsole.exe"
  Delete "${APP_DIR}\ConPTY-LICENSE.txt"
  Delete "${APP_DIR}\build-id"
  RMDir "${APP_DIR}"
  Delete "$INSTDIR\Uninstall.exe"
  SetOutPath "$TEMP"
  RMDir "$INSTDIR"
SectionEnd

Unicode True
RequestExecutionLevel user
SetCompressor /SOLID lzma
; A skipped file would leave two versions mixed.
AllowSkipFiles off

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Houki"
!define STAGE "$INSTDIR\.houki-new"

Name "Houki"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\Houki"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"

VIProductVersion "${VI_VERSION}"
VIAddVersionKey "ProductName" "Houki"
VIAddVersionKey "FileDescription" "Houki Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "CompanyName" "meowrisa"
VIAddVersionKey "LegalCopyright" "Copyright meowrisa"

!define MUI_ICON "${ICON_PATH}"
!define MUI_UNICON "${ICON_PATH}"
!define MUI_COMPONENTSPAGE_NODESC
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\houki.exe"
!insertmacro MUI_PAGE_FINISH

!define MUI_UNCONFIRMPAGE_TEXT_TOP "This will remove Houki and its shortcuts. Your settings and saved accounts in %LOCALAPPDATA%\aaacord-rust-dev will NOT be deleted."
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Var Relaunch

Function .onInit
  SetShellVarContext current
  ${GetParameters} $R0
  ${GetOptions} $R0 "/RELAUNCH" $0
  ${IfNot} ${Errors}
  ${AndIf} $0 == ""
    StrCpy $Relaunch 1
  ${EndIf}

  ${GetOptions} $R0 "/WAITPID=" $0
  ${IfNot} ${Errors}
    ; Only accept a nonzero PID that round-trips as unsigned decimal.
    IntFmt $2 "%u" $0
    ${If} $2 == $0
    ${AndIf} $2 != "0"
      System::Call 'kernel32::OpenProcess(i 0x00100000, i 0, i r0) p.r1'
      ${If} $1 != 0
        System::Call 'kernel32::WaitForSingleObject(p r1, i 20000)'
        System::Call 'kernel32::CloseHandle(p r1)'
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ClearErrors
FunctionEnd

Function .onInstSuccess
  ${If} ${Silent}
  ${AndIf} $Relaunch == 1
    Exec '"$INSTDIR\houki.exe"'
  ${EndIf}
FunctionEnd

; The updater has closed Houki to run this, so bring the old one back.
Function .onInstFailed
  SetOutPath "$INSTDIR"
  Call Recover
  ; Recover keeps this folder only when files are still out of place.
  StrCpy $0 "--update-failed"
  ${If} ${FileExists} "${STAGE}\swapping\*.*"
    StrCpy $0 "--restore-failed"
  ${EndIf}
  ${If} ${Silent}
  ${AndIf} $Relaunch == 1
  ${AndIf} ${FileExists} "$INSTDIR\houki.exe"
    Exec '"$INSTDIR\houki.exe" $0'
  ${EndIf}
FunctionEnd

; Fail before changing any files if one of the large ones is in use.
!macro CheckWritable ID FILE
  StrCpy $0 20
  retry_${ID}:
    IfFileExists "$INSTDIR\${FILE}" 0 ready_${ID}
    ; GENERIC_WRITE, no sharing, OPEN_EXISTING
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\${FILE}", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p.r1'
    ${If} $1 != -1
      System::Call 'kernel32::CloseHandle(p r1)'
      Goto ready_${ID}
    ${EndIf}
    ${If} ${Silent}
      ${If} $0 > 0
        IntOp $0 $0 - 1
        Sleep 500
        Goto retry_${ID}
      ${EndIf}
    ${Else}
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Close Houki, then click Retry to continue." IDRETRY retry_${ID}
    ${EndIf}
    SetErrorLevel 2
    Abort
  ready_${ID}:
!macroend

; Even when the updater's process has exited.
!macro CheckHoukiClosed
  !insertmacro CheckWritable exe "houki.exe"
  !insertmacro CheckWritable dave "libdave.dll"
  !insertmacro CheckWritable emoji "assets\twemoji-17.0.3.zip"
!macroend

!macro Payload action
  !insertmacro ${action} "libdave.dll"
  !insertmacro ${action} "assets\twemoji-17.0.3.zip"
  !insertmacro ${action} "licenses\libdave.txt"
  !insertmacro ${action} "licenses\boringssl.txt"
  !insertmacro ${action} "licenses\mlspp.txt"
  !insertmacro ${action} "licenses\nlohmann-json.txt"
  !insertmacro ${action} "licenses\twemoji.txt"
  !insertmacro ${action} "licenses\discord-emoji.txt"
  !insertmacro ${action} "Uninstall.exe"
  !insertmacro ${action} "houki.exe"
!macroend

!macro Swap file
  IfFileExists "$INSTDIR\${file}\*.*" failed
  ${If} ${FileExists} "$INSTDIR\${file}"
    Rename "$INSTDIR\${file}" "$INSTDIR\${file}.old"
    IfErrors failed
  ${EndIf}
  Rename "${STAGE}\${file}" "$INSTDIR\${file}"
  IfErrors failed
!macroend

; Without a backup, the installed file is either untouched or already restored. Never move it.
!macro Undo file
  ${If} ${FileExists} "$INSTDIR\${file}.old"
    ${If} ${FileExists} "$INSTDIR\${file}"
      Rename "$INSTDIR\${file}" "${STAGE}\${file}"
    ${EndIf}
    Rename "$INSTDIR\${file}.old" "$INSTDIR\${file}"
  ${EndIf}
!macroend

!macro Clean file
  Delete "${STAGE}\${file}"
  ${If} ${FileExists} "$INSTDIR\${file}.old"
    ${If} ${FileExists} "$INSTDIR\${file}"
      Delete "$INSTDIR\${file}.old"
    ${Else}
      Rename "$INSTDIR\${file}.old" "$INSTDIR\${file}"
    ${EndIf}
  ${EndIf}
!macroend

!macro RemoveStage
  RMDir "${STAGE}\assets"
  RMDir "${STAGE}\licenses"
  RMDir "${STAGE}"
!macroend

Function Recover
  ClearErrors
  ${If} ${FileExists} "${STAGE}\swapping\*.*"
    !insertmacro Payload Undo
    IfErrors recoveryFailed
    RMDir "${STAGE}\swapping"
    IfErrors recoveryFailed
  ${EndIf}
  !insertmacro Payload Clean
  IfErrors recoveryFailed
  !insertmacro RemoveStage
  ClearErrors
  Return
  recoveryFailed:
    SetErrors
FunctionEnd

Section "Houki (required)" SecMain
  SectionIn RO
  !insertmacro CheckHoukiClosed
  SetOutPath "$INSTDIR"
  Call Recover
  IfErrors failed
  SetOutPath "${STAGE}"
  File "${SOURCE_DIR}\houki.exe"
  File "${SOURCE_DIR}\libdave.dll"
  SetOutPath "${STAGE}\assets"
  File "${SOURCE_DIR}\assets\twemoji-17.0.3.zip"
  SetOutPath "${STAGE}\licenses"
  File "${SOURCE_DIR}\licenses\libdave.txt"
  File "${SOURCE_DIR}\licenses\boringssl.txt"
  File "${SOURCE_DIR}\licenses\mlspp.txt"
  File "${SOURCE_DIR}\licenses\nlohmann-json.txt"
  File "${SOURCE_DIR}\licenses\twemoji.txt"
  File "${SOURCE_DIR}\licenses\discord-emoji.txt"

  SetOutPath "$INSTDIR"
  WriteUninstaller "${STAGE}\Uninstall.exe"
  CreateDirectory "$INSTDIR\assets"
  CreateDirectory "$INSTDIR\licenses"
  IfErrors failed
  CreateDirectory "${STAGE}\swapping"
  IfErrors failed
  !insertmacro Payload Swap
  RMDir "${STAGE}\swapping"
  IfErrors failed
  Call Recover
  Goto installed

  failed:
    SetErrorLevel 2
    Abort

  installed:
  CreateShortcut "$SMPROGRAMS\Houki.lnk" "$INSTDIR\houki.exe"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Houki"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "meowrisa"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLInfoAbout" "https://github.com/meowrisa/houki"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\houki.exe,0"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" $0
SectionEnd

Section /o "Desktop shortcut" SecDesktop
  CreateShortcut "$DESKTOP\Houki.lnk" "$INSTDIR\houki.exe"
SectionEnd

!macro RemoveFile file
  Delete "$INSTDIR\${file}"
  Delete "$INSTDIR\${file}.old"
  Delete "${STAGE}\${file}"
!macroend

Section "Uninstall"
  SetShellVarContext current
  !insertmacro CheckHoukiClosed
  SetOutPath "$TEMP"
  !insertmacro Payload RemoveFile
  RMDir "${STAGE}\swapping"
  !insertmacro RemoveStage
  RMDir "$INSTDIR\assets"
  RMDir "$INSTDIR\licenses"
  RMDir "$INSTDIR"
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 == "$INSTDIR"
    Delete "$SMPROGRAMS\Houki.lnk"
    Delete "$DESKTOP\Houki.lnk"
    DeleteRegKey HKCU "${UNINSTALL_KEY}"
  ${EndIf}
SectionEnd

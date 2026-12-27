; Compile with NSIS 3 after a release build. See packaging/windows/README.md.
Unicode true
RequestExecutionLevel user
ManifestDPIAware true
ManifestSupportedOS all
SetCompressor /SOLID lzma
AllowSkipFiles off

!include "MUI2.nsh"
!include "x64.nsh"
!include "WinVer.nsh"

!define ROOT "..\.."
!searchparse /file "${ROOT}\Cargo.toml" 'version = "' VERSION '"'
!ifndef TARGET
  !ifdef NSIS_WIN32_MAKENSIS
    !define TARGET "x86_64-pc-windows-msvc"
  !else
    !define TARGET "x86_64-pc-windows-gnu"
  !endif
!endif
!define APP "container-viewer.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\ContainerViewer"
Name "ContainerViewer"
OutFile "${ROOT}\target\container-viewer_${VERSION}_x64_setup.exe"
InstallDir "$LOCALAPPDATA\Programs\ContainerViewer"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "ContainerViewer"
VIAddVersionKey "FileDescription" "ContainerViewer Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "ContainerViewer contributors"

!define MUI_ICON "container-viewer.ico"
!define MUI_UNICON "container-viewer.ico"
!define MUI_COMPONENTSPAGE_NODESC
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Russian"

LangString Desktop ${LANG_ENGLISH} "Desktop shortcut"
LangString Desktop ${LANG_RUSSIAN} "Ярлык на рабочем столе"
LangString Unsupported ${LANG_ENGLISH} "ContainerViewer requires 64-bit Windows 10 or later."
LangString Unsupported ${LANG_RUSSIAN} "Для ContainerViewer нужна 64-разрядная Windows 10 или новее."
LangString InUse ${LANG_ENGLISH} "Close ContainerViewer and try again."
LangString InUse ${LANG_RUSSIAN} "Закройте ContainerViewer и повторите попытку."
LangString WrongFolder ${LANG_ENGLISH} "Use the registered installation folder for updates and removal, or an empty folder for a new installation."
LangString WrongFolder ${LANG_RUSSIAN} "Для обновления и удаления используйте папку установленного приложения. Для новой установки нужна пустая папка."
LangString RegisterFailed ${LANG_ENGLISH} "Setup could not register the installation folder. Check your Windows account permissions and try again."
LangString RegisterFailed ${LANG_RUSSIAN} "Не удалось зарегистрировать папку установки. Проверьте права учётной записи Windows и повторите попытку."
LangString FolderFailed ${LANG_ENGLISH} "Setup cannot write to the installation folder. Check the path and permissions, then try again."
LangString FolderFailed ${LANG_RUSSIAN} "Не удалось записать файлы в папку установки. Проверьте путь и права доступа, затем повторите попытку."

Function .onInit
  ${IfNot} ${RunningX64}
  ${OrIfNot} ${AtLeastWin10}
    MessageBox MB_OK|MB_ICONSTOP "$(Unsupported)" /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

; Never overwrite a pre-existing shortcut or claim it for uninstallation.
!macro Shortcut Path Marker
  ${IfNot} ${FileExists} "${Path}\ContainerViewer.lnk"
    ClearErrors
    CreateShortcut "${Path}\ContainerViewer.lnk" "$INSTDIR\${APP}"
    ${IfNot} ${Errors}
      WriteRegDWORD HKCU "${UNINSTALL_KEY}" "${Marker}" 1
    ${EndIf}
  ${EndIf}
!macroend

Section "ContainerViewer ${VERSION}" Core
  SectionIn RO
  SetRegView 64
  SetShellVarContext current
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 == ""
    ; A pending extraction authorizes a retry only at its own path. Unlike
    ; a completed install it never prevents starting in a new empty folder.
    ReadRegStr $1 HKCU "${UNINSTALL_KEY}" "PendingLocation"
    ${If} $1 != "$INSTDIR"
    ${AndIf} ${FileExists} "$INSTDIR\*.*"
      System::Call 'shlwapi::PathIsDirectoryEmptyW(w "$INSTDIR") i .r1'
      ${If} $1 == 0
        MessageBox MB_OK|MB_ICONSTOP "$(WrongFolder)" /SD IDOK
        Abort
      ${EndIf}
    ${EndIf}
  ${ElseIf} $0 != "$INSTDIR"
    MessageBox MB_OK|MB_ICONSTOP "$(WrongFolder)" /SD IDOK
    Abort
  ${EndIf}
  ; Test write access without truncating the previous executable.
  ${If} ${FileExists} "$INSTDIR\${APP}"
    ClearErrors
    FileOpen $2 "$INSTDIR\${APP}" a
    ${If} ${Errors}
      MessageBox MB_OK|MB_ICONSTOP "$(InUse)" /SD IDOK
      Abort
    ${EndIf}
    FileClose $2
  ${EndIf}
  ClearErrors
  SetOutPath "$INSTDIR"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(FolderFailed)" /SD IDOK
    Abort
  ${EndIf}
  ${If} $0 == ""
    WriteRegStr HKCU "${UNINSTALL_KEY}" "PendingLocation" "$INSTDIR"
    ${If} ${Errors}
      MessageBox MB_OK|MB_ICONSTOP "$(RegisterFailed)" /SD IDOK
      Abort
    ${EndIf}
  ${EndIf}
  File "${ROOT}\target\${TARGET}\release\${APP}"
  File "${ROOT}\README.md"
  File "${ROOT}\README.ru.md"
  File "${ROOT}\LICENSE"
  File "${ROOT}\ui\fonts\*-OFL.txt"
  File /oname=Lucide-LICENSE.txt "${ROOT}\ui\icons\LICENSE"
  File /oname=winit-LICENSE.txt "${ROOT}\vendor\winit\LICENSE"
  File /oname=winit-CHANGES.md "${ROOT}\vendor\winit\CHANGES.md"
  SetOutPath "$INSTDIR\docs"
  File "${ROOT}\docs\guide.md"
  File "${ROOT}\docs\guide.ru.md"
  File "${ROOT}\docs\builds.md"
  File "${ROOT}\docs\builds.ru.md"
  SetOutPath "$INSTDIR\docs\screenshots"
  File "${ROOT}\docs\screenshots\containers.png"
  File "${ROOT}\docs\screenshots\images.png"
  File "${ROOT}\docs\screenshots\logs.png"
  File "${ROOT}\docs\screenshots\volumes.png"
  File "${ROOT}\docs\screenshots\builds.png"
  File "${ROOT}\docs\screenshots\disk-usage.png"
  SetOutPath "$INSTDIR"
  ClearErrors
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(FolderFailed)" /SD IDOK
    Abort
  ${EndIf}
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(RegisterFailed)" /SD IDOK
    Abort
  ${EndIf}
  DeleteRegValue HKCU "${UNINSTALL_KEY}" "PendingLocation"
  !insertmacro Shortcut "$SMPROGRAMS" "StartShortcut"

  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "ContainerViewer"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "ContainerViewer contributors"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${APP}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  SectionGetSize ${Core} $0
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" $0
SectionEnd

Section /o "$(Desktop)"
  !insertmacro Shortcut "$DESKTOP" "DesktopShortcut"
SectionEnd

Section "Uninstall"
  SetRegView 64
  SetShellVarContext current
  SetOutPath "$TEMP"
  ReadRegStr $0 HKCU "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 != "$INSTDIR"
    MessageBox MB_OK|MB_ICONSTOP "$(WrongFolder)" /SD IDOK
    Abort
  ${EndIf}
  ClearErrors
  Delete "$INSTDIR\${APP}"
  ${If} ${Errors}
    MessageBox MB_OK|MB_ICONSTOP "$(InUse)" /SD IDOK
    Abort
  ${EndIf}
  ReadRegDWORD $0 HKCU "${UNINSTALL_KEY}" "DesktopShortcut"
  ${If} $0 == 1
    Delete "$DESKTOP\ContainerViewer.lnk"
  ${EndIf}
  ReadRegDWORD $0 HKCU "${UNINSTALL_KEY}" "StartShortcut"
  ${If} $0 == 1
    Delete "$SMPROGRAMS\ContainerViewer.lnk"
  ${EndIf}
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\README.ru.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\docs\guide.md"
  Delete "$INSTDIR\docs\guide.ru.md"
  Delete "$INSTDIR\docs\builds.md"
  Delete "$INSTDIR\docs\builds.ru.md"
  Delete "$INSTDIR\docs\screenshots\containers.png"
  Delete "$INSTDIR\docs\screenshots\images.png"
  Delete "$INSTDIR\docs\screenshots\logs.png"
  Delete "$INSTDIR\docs\screenshots\volumes.png"
  Delete "$INSTDIR\docs\screenshots\builds.png"
  Delete "$INSTDIR\docs\screenshots\disk-usage.png"
  RMDir "$INSTDIR\docs\screenshots"
  RMDir "$INSTDIR\docs"
  Delete "$INSTDIR\Inter-OFL.txt"
  Delete "$INSTDIR\JetBrainsMono-OFL.txt"
  Delete "$INSTDIR\Lucide-LICENSE.txt"
  Delete "$INSTDIR\winit-LICENSE.txt"
  Delete "$INSTDIR\winit-CHANGES.md"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd

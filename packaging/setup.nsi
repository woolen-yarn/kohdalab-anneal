Unicode true
Name "KohdaLab Anneal ${VERSION}"
OutFile "${OUTPUT}"
InstallDir "$PROGRAMFILES64\Kohdalab\KohdaLab Anneal"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
InstType "KohdaLab Anneal"
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\KohdaLab Anneal"

Function .onInit
  SetRegView 64
  SetShellVarContext all
  StrCpy $INSTDIR "$PROGRAMFILES64\Kohdalab\KohdaLab Anneal"
FunctionEnd

Section
  SetOutPath "$INSTDIR"
  File /r "${PAYLOAD}\*"
  WriteUninstaller "$INSTDIR\Uninstall KohdaLab Anneal.exe"
  CreateShortcut "$SMPROGRAMS\KohdaLab Anneal.lnk" "$INSTDIR\kohdalab-anneal.exe"
  CreateShortcut "$SMPROGRAMS\KohdaLab Anneal (Multi).lnk" "$INSTDIR\kohdalab-anneal.exe" "--multi-furnace"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "KohdaLab Anneal"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\kohdalab-anneal.exe"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "KohdaLab"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall KohdaLab Anneal.exe"'
SectionEnd

Function un.onInit
  SetRegView 64
  SetShellVarContext all
  StrCmp $INSTDIR "$PROGRAMFILES64\Kohdalab\KohdaLab Anneal" expected
    Abort
  expected:
FunctionEnd

; Removes only what Setup installed; settings, logs and recipes live in the
; user's profile and are kept.
Section "Uninstall"
  Delete "$SMPROGRAMS\KohdaLab Anneal.lnk"
  Delete "$SMPROGRAMS\KohdaLab Anneal (Multi).lnk"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  Delete "$INSTDIR\kohdalab-anneal.exe"
  Delete "$INSTDIR\kohdalab-anneal-cli.exe"
  Delete "$INSTDIR\icon.png"
  Delete "$INSTDIR\assets\icon.png"
  Delete "$INSTDIR\docs\README.md"
  Delete "$INSTDIR\docs\images\kohdalab-anneal.png"
  RMDir "$INSTDIR\docs\images"
  RMDir "$INSTDIR\docs"
  RMDir "$INSTDIR\assets"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\SAFETY.md"
  Delete "$INSTDIR\CHANGELOG.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD_PARTY_NOTICES.md"
  RMDir /r "$INSTDIR\bindings"
  RMDir /r "$INSTDIR\examples"
  RMDir /r "$INSTDIR\third-party-licenses"
  Delete "$INSTDIR\Uninstall KohdaLab Anneal.exe"
  RMDir "$INSTDIR"
SectionEnd

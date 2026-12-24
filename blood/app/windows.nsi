; The installer for Windows, which `windows.ps1 -Installer` builds. It installs for one user, so
; that it needs no administrator. Meetings, recordings and models stay when the app is removed.
Unicode true
!include MUI2.nsh
!include FileFunc.nsh
!define NAME "Meetily Blood"
!define ENTRY "Software\Microsoft\Windows\CurrentVersion\Uninstall\MeetilyBlood"

Name "${NAME}"
OutFile "${OUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Meetily Blood"
InstallDirRegKey HKCU "${ENTRY}" InstallLocation
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey ProductName "${NAME}"
VIAddVersionKey FileDescription "${NAME} setup"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey LegalCopyright "MIT License"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\meetily.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE English

; Windows can't replace a program that runs, and a recording must not be cut off.
!macro WAIT_FOR_END
again:
    FindWindow $0 "MeetilyBloodTray"
    StrCmp $0 0 ended
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Meetily is running. Quit it from its icon next to the clock first." /SD IDCANCEL IDRETRY again
    SetErrorLevel 2
    Quit
ended:
!macroend

Section
    !insertmacro WAIT_FOR_END
    SetOutPath $INSTDIR
    File /r "${FROM}\*.*"
    WriteUninstaller "$INSTDIR\uninstall.exe"
    CreateShortcut "$SMPROGRAMS\${NAME}.lnk" "$INSTDIR\meetily.exe"
    WriteRegStr HKCU "${ENTRY}" DisplayName "${NAME}"
    WriteRegStr HKCU "${ENTRY}" DisplayVersion "${VERSION}"
    WriteRegStr HKCU "${ENTRY}" DisplayIcon "$INSTDIR\meetily.exe"
    WriteRegStr HKCU "${ENTRY}" Publisher "Meetily"
    WriteRegStr HKCU "${ENTRY}" InstallLocation "$INSTDIR"
    WriteRegStr HKCU "${ENTRY}" UninstallString '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKCU "${ENTRY}" QuietUninstallString '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKCU "${ENTRY}" NoModify 1
    WriteRegDWORD HKCU "${ENTRY}" NoRepair 1
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    WriteRegDWORD HKCU "${ENTRY}" EstimatedSize $0
SectionEnd

Section Uninstall
    !insertmacro WAIT_FOR_END
    ; Only what the installer has put there, in case the user chose a folder with other files.
    !include "${LIST}"
    Delete "$INSTDIR\uninstall.exe"
    RMDir "$INSTDIR"
    Delete "$SMPROGRAMS\${NAME}.lnk"
    DeleteRegKey HKCU "${ENTRY}"
SectionEnd

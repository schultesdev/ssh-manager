; NSIS installer for SSH-Connect.
;
; Built in CI with:
;   makensis /DVERSION=<x.y.z> /DSOURCE=<build-dir> /DOUTFILE=<setup.exe> installer.nsi
;
; VERSION and OUTFILE must be given on the command line; SOURCE defaults to
; the workspace target/release directory next to this script's repo layout.

!include "MUI2.nsh"
!include "FileFunc.nsh"

!ifndef VERSION
  !error "VERSION must be defined (/DVERSION=0.1.0)"
!endif
!ifndef OUTFILE
  !error "OUTFILE must be defined (/DOUTFILE=SSH-Connect-Setup.exe)"
!endif
!ifndef SOURCE
  !define SOURCE "${__FILEDIR__}\..\..\target\release"
!endif

Name "SSH-Connect"
OutFile "${OUTFILE}"
Unicode true
InstallDir "$PROGRAMFILES64\SSH-Connect"
InstallDirRegKey HKLM "Software\SSH-Connect" "InstallDir"
RequestExecutionLevel admin

!define REG_UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\SSH-Connect"
!define APP_URL "https://github.com/schultesdev/ssh-manager"

!define MUI_ABORTWARNING
!define MUI_ICON "${__FILEDIR__}\..\icons\ssh-connect.ico"
!define MUI_UNICON "${__FILEDIR__}\..\icons\ssh-connect.ico"
!insertmacro MUI_PAGE_LICENSE "${__FILEDIR__}\..\..\LICENSE"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "German"

Section "SSH-Connect (required)" SecCore
  SectionIn RO
  SetOutPath "$INSTDIR"
  File "${SOURCE}\ssh-connect.exe"
  File "${SOURCE}\ssh-connect-helper.exe"
  File "${__FILEDIR__}\..\icons\ssh-connect.ico"
  WriteRegStr HKLM "Software\SSH-Connect" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "${REG_UNINSTALL}" "DisplayName" "SSH-Connect"
  WriteRegStr HKLM "${REG_UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${REG_UNINSTALL}" "DisplayIcon" "$INSTDIR\ssh-connect.ico"
  WriteRegStr HKLM "${REG_UNINSTALL}" "Publisher" "Gregor Schulte"
  WriteRegStr HKLM "${REG_UNINSTALL}" "URLInfoAbout" "${APP_URL}"
  WriteRegStr HKLM "${REG_UNINSTALL}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteUninstaller "$INSTDIR\uninstall.exe"
  ; Estimate the installed size for the software list (in KiB).
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKLM "${REG_UNINSTALL}" "EstimatedSize" "$0"
SectionEnd

Section "Start-menu shortcut" SecStartMenu
  CreateDirectory "$SMPROGRAMS\SSH-Connect"
  CreateShortcut "$SMPROGRAMS\SSH-Connect\SSH-Connect.lnk" \
    "$INSTDIR\ssh-connect.exe" "" "$INSTDIR\ssh-connect.ico"
  CreateShortcut "$SMPROGRAMS\SSH-Connect\Uninstall SSH-Connect.lnk" \
    "$INSTDIR\uninstall.exe"
SectionEnd

Section /o "Desktop shortcut" SecDesktop
  CreateShortcut "$DESKTOP\SSH-Connect.lnk" \
    "$INSTDIR\ssh-connect.exe" "" "$INSTDIR\ssh-connect.ico"
SectionEnd

LangString DescCore ${LANG_ENGLISH} "The program files for SSH-Connect."
LangString DescStartMenu ${LANG_ENGLISH} "Create shortcuts in the start menu."
LangString DescDesktop ${LANG_ENGLISH} "Create a shortcut on the desktop."
LangString DescCore ${LANG_GERMAN} "Die Programmdateien von SSH-Connect."
LangString DescStartMenu ${LANG_GERMAN} "Verknuepfungen im Startmenue anlegen."
LangString DescDesktop ${LANG_GERMAN} "Eine Verknuepfung auf dem Desktop anlegen."

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} $(DescCore)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecStartMenu} $(DescStartMenu)
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} $(DescDesktop)
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  Delete "$SMPROGRAMS\SSH-Connect\SSH-Connect.lnk"
  Delete "$SMPROGRAMS\SSH-Connect\Uninstall SSH-Connect.lnk"
  RMDir "$SMPROGRAMS\SSH-Connect"
  Delete "$DESKTOP\SSH-Connect.lnk"
  Delete "$INSTDIR\ssh-connect.exe"
  Delete "$INSTDIR\ssh-connect-helper.exe"
  Delete "$INSTDIR\ssh-connect.ico"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "Software\SSH-Connect"
  DeleteRegKey HKLM "${REG_UNINSTALL}"
SectionEnd

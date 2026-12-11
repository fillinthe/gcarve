; One setup program for every Windows from 7 to 11: it holds the three builds and installs the one for this PC.
; Per user (no administrator rights): %LOCALAPPDATA%\Programs\GCarve, Start menu + desktop shortcuts, .tlp opens
; in GCarve, an entry in Apps / Programs to remove it. Built by installer.sh (makensis -DVERSION -DSRC -DICON -DOUTFILE).
; Silent: Setup.exe /S   (uninstall: uninstall.exe /S). Settings in %APPDATA%\GCarve are never touched.
Unicode true
SetCompressor /SOLID lzma
!include MUI2.nsh
!include x64.nsh
!include WinVer.nsh

Name "GCarve"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\GCarve"
RequestExecutionLevel user
ManifestDPIAware true
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "GCarve"
VIAddVersionKey "FileDescription" "GCarve Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "GWorkshop"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\gcarve.exe"
; the second tick box of the last page: the desktop shortcut (on by default; a silent install always makes it)
!define MUI_FINISHPAGE_SHOWREADME ""
!define MUI_FINISHPAGE_SHOWREADME_TEXT "Desktop shortcut"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!define MUI_FINISHPAGE_LINK "From GWorkshop · gworkshop.app"
!define MUI_FINISHPAGE_LINK_LOCATION "https://gworkshop.app"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
; the app's languages; Windows' own language picks one, English otherwise
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Spanish"
!insertmacro MUI_LANGUAGE "German"
!insertmacro MUI_LANGUAGE "French"
!insertmacro MUI_LANGUAGE "Italian"
!insertmacro MUI_LANGUAGE "Portuguese"
!insertmacro MUI_LANGUAGE "Dutch"
!insertmacro MUI_LANGUAGE "Polish"
!insertmacro MUI_LANGUAGE "Turkish"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "Korean"
!insertmacro MUI_LANGUAGE "Vietnamese"

!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\GCarve"

Section
  SetOutPath "$INSTDIR"
  ; a running GCarve can't be overwritten but can step aside (the app clears *.old at its next start, like its own updater)
  Delete "$INSTDIR\gcarve.exe.old"
  Rename "$INSTDIR\gcarve.exe" "$INSTDIR\gcarve.exe.old"
  ClearErrors
  ; 64-bit Windows 10 / 11 (and Windows 11 on ARM, which runs x64 programs) / 64-bit Windows 7 / 8 / anything 32-bit
  StrCpy $0 "x86"
  ${If} ${RunningX64}
    StrCpy $0 "win7"
    ${If} ${AtLeastWin10}
      StrCpy $0 "x64"
    ${EndIf}
  ${ElseIf} ${IsNativeARM64}
  ${AndIf} ${AtLeastBuild} 22000
    StrCpy $0 "x64"
  ${EndIf}
  ${If} $0 == "x64"
    File "/oname=gcarve.exe" "${SRC}\GCarve-${VERSION}-Windows-x64\gcarve.exe"
  ${ElseIf} $0 == "win7"
    File "/oname=gcarve.exe" "${SRC}\GCarve-${VERSION}-Windows-win7-x64\gcarve.exe"
  ${Else}
    File "/oname=gcarve.exe" "${SRC}\GCarve-${VERSION}-Windows-win7-x86\gcarve.exe"
  ${EndIf}
  SetOutPath "$INSTDIR\samples"
  File "${SRC}\GCarve-${VERSION}-Windows-x64\samples\*.*"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\GCarve.lnk" "$INSTDIR\gcarve.exe"
  ${If} ${Silent}
    Call DesktopShortcut
  ${EndIf}
  WriteRegStr HKCU "${UNKEY}" "DisplayName" "GCarve"
  WriteRegStr HKCU "${UNKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNKEY}" "Publisher" "GWorkshop"
  WriteRegStr HKCU "${UNKEY}" "DisplayIcon" "$INSTDIR\gcarve.exe"
  WriteRegStr HKCU "${UNKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNKEY}" "URLInfoAbout" "https://gcarve.app"
  WriteRegStr HKCU "${UNKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNKEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNKEY}" "NoRepair" 1
  WriteRegStr HKCU "Software\Classes\.tlp" "" "GCarve.Project"
  WriteRegStr HKCU "Software\Classes\GCarve.Project" "" "GCarve project"
  WriteRegStr HKCU "Software\Classes\GCarve.Project\DefaultIcon" "" "$INSTDIR\gcarve.exe,0"
  WriteRegStr HKCU "Software\Classes\GCarve.Project\shell\open\command" "" '"$INSTDIR\gcarve.exe" "%1"'
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Function DesktopShortcut
  CreateShortcut "$DESKTOP\GCarve.lnk" "$INSTDIR\gcarve.exe"
FunctionEnd

Section "Uninstall"
  Delete "$INSTDIR\gcarve.exe"
  Delete "$INSTDIR\*.old"
  ; an in-place update unpacks the whole zip here
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\run-tests.cmd"
  Delete "$INSTDIR\uninstall.exe"
  RMDir /r "$INSTDIR\samples"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\GCarve.lnk"
  Delete "$DESKTOP\GCarve.lnk"
  DeleteRegKey HKCU "${UNKEY}"
  DeleteRegKey HKCU "Software\Classes\GCarve.Project"
  ReadRegStr $0 HKCU "Software\Classes\.tlp" ""
  ${If} $0 == "GCarve.Project"
    DeleteRegKey HKCU "Software\Classes\.tlp"
  ${EndIf}
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

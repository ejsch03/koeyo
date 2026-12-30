; koeyo's installer, which publish.sh makes. It installs koeyo for whoever runs it, without
; asking for an administrator, and takes these:
;   VERSION   such as 0.1.0
;   EXE       the client
;   ICON      its icon (client/build.rs draws it)
;   LICENSES  licenses.txt
;   OUT       where the installer goes
; koeyo updates itself with it: `koeyo-setup.exe /S /relaunch` installs without a word, and
; starts koeyo again.
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!include "MUI2.nsh"
!include "FileFunc.nsh"

!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\koeyo"

Name "koeyo"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\koeyo"
; (An update goes where koeyo is.)
InstallDirRegKey HKCU "${UNINSTALL}" "InstallLocation"
BrandingText "koeyo ${VERSION}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "koeyo"
VIAddVersionKey "FileDescription" "Installs koeyo"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "koeyo"

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_FINISHPAGE_RUN "$INSTDIR\koeyo.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start koeyo"
!define MUI_FINISHPAGE_TITLE "koeyo is installed"
!define MUI_FINISHPAGE_TEXT "You'll find it in the Start menu and on the desktop."

!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

; A koeyo that runs, perhaps hidden in the tray, keeps its file from being replaced.
!macro CloseKoeyo
  nsExec::Exec 'taskkill /IM koeyo.exe /F'
  Pop $0
  Sleep 400
!macroend

; An update may bring another icon. A koeyo that's pinned to the taskbar keeps the old one until
; Windows is told twice: that icons may have changed (then it forgets those that it has), and, a
; little later, that this program's did (then the taskbar gets it again). Neither is enough alone.
!macro NewIcon PROGRAM
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0x1000, p 0, p 0)'
  Sleep 4000
  System::Call '*(p, i, i, &w260, &w80) p .r1'
  ; (692 is that structure's size, and 0x4000 asks for the number of the program's image.)
  System::Call 'shell32::SHGetFileInfoW(w "${PROGRAM}", i 0, p r1, i 692, i 0x4000)'
  System::Call '*$1(p, i .r2)'
  System::Free $1
  System::Call 'shell32::SHUpdateImageW(w "${PROGRAM}", i 0, i 0, i r2)'
  ; (An event without a file, only to pass the last one on before the installer ends.)
  System::Call 'shell32::SHChangeNotify(i 0, i 0x1000, p 0, p 0)'
!macroend

Section
  !insertmacro CloseKoeyo
  SetOutPath "$INSTDIR"
  File "/oname=koeyo.exe" "${EXE}"
  File "/oname=licenses.txt" "${LICENSES}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortcut "$SMPROGRAMS\koeyo.lnk" "$INSTDIR\koeyo.exe"
  CreateShortcut "$DESKTOP\koeyo.lnk" "$INSTDIR\koeyo.exe"

  ; For Windows' list of installed apps.
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "koeyo"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\koeyo.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "Publisher" "koeyo"
  WriteRegStr HKCU "${UNINSTALL}" "URLInfoAbout" "https://koeyo.rustychads.com/"
  WriteRegStr HKCU "${UNINSTALL}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTALL}" "EstimatedSize" "$0"
SectionEnd

; An update that koeyo started: koeyo starts again, once it's installed.
Function .onInstSuccess
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/relaunch" $1
  IfErrors +2
  Exec '"$INSTDIR\koeyo.exe"'
  ; (That takes a few seconds, for which nobody has to wait.)
  HideWindow
  !insertmacro NewIcon "$INSTDIR\koeyo.exe"
FunctionEnd

; The settings stay (in the user's AppData), for if koeyo comes back.
Section "Uninstall"
  !insertmacro CloseKoeyo
  Delete "$INSTDIR\koeyo.exe"
  Delete "$INSTDIR\licenses.txt"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\koeyo.lnk"
  Delete "$DESKTOP\koeyo.lnk"
  DeleteRegKey HKCU "${UNINSTALL}"
  ; If koeyo opens when the computer starts (client/src/autostart.rs).
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "koeyo"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "koeyo"
  ; What Windows shows with notifications, and tells of clicks (client/src/popup.rs).
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\koeyo"
  DeleteRegKey HKCU "Software\Classes\CLSID\{00343CBD-E843-433F-A87B-63CD6573553A}"
SectionEnd

; RepoHive installer for Windows (NSIS 3, built by scripts/package.sh).
; Parameters: -DVERSION=... -DEXE=path\repohive.exe -DROOT=repository -DOUTFILE=...

Unicode true
!include "MUI2.nsh"

!ifndef VERSION
  !error "Missing -DVERSION"
!endif

Name "RepoHive ${VERSION}"
OutFile "${OUTFILE}"
InstallDir "$PROGRAMFILES64\RepoHive"
InstallDirRegKey HKLM "Software\RepoHive" "InstallDir"
RequestExecutionLevel admin
SetCompressor /SOLID lzma

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\RepoHive"
!define MUI_ICON "..\icons\repohive.ico"
!define MUI_UNICON "..\icons\repohive.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\repohive.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "Czech"

Section "RepoHive"
  SetOutPath "$INSTDIR"
  File "/oname=repohive.exe" "${EXE}"
  File "/oname=LICENSE.txt" "${ROOT}\LICENSE"
  File "/oname=THIRD-PARTY-LICENSES.html" "${ROOT}\docs\THIRD-PARTY-LICENSES.html"
  ; Agents installed on servers RepoHive connects to.
  SetOutPath "$INSTDIR\agents\x86_64-unknown-linux-musl"
  File "${ROOT}\target\agents\x86_64-unknown-linux-musl\repohive-agent"
  SetOutPath "$INSTDIR\agents\aarch64-unknown-linux-musl"
  File "${ROOT}\target\agents\aarch64-unknown-linux-musl\repohive-agent"
  SetOutPath "$INSTDIR\agents\x86_64-pc-windows-gnu"
  File "${ROOT}\target\agents\x86_64-pc-windows-gnu\repohive-agent.exe"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortCut "$SMPROGRAMS\RepoHive.lnk" "$INSTDIR\repohive.exe"

  WriteRegStr HKLM "Software\RepoHive" "InstallDir" "$INSTDIR"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "RepoHive"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "Publisher" "RepoHive"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\repohive.exe"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

; The user's data in %APPDATA%\repohive stays.
Section "Uninstall"
  Delete "$INSTDIR\repohive.exe"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\THIRD-PARTY-LICENSES.html"
  Delete "$INSTDIR\agents\x86_64-unknown-linux-musl\repohive-agent"
  Delete "$INSTDIR\agents\aarch64-unknown-linux-musl\repohive-agent"
  Delete "$INSTDIR\agents\x86_64-pc-windows-gnu\repohive-agent.exe"
  RMDir "$INSTDIR\agents\x86_64-unknown-linux-musl"
  RMDir "$INSTDIR\agents\aarch64-unknown-linux-musl"
  RMDir "$INSTDIR\agents\x86_64-pc-windows-gnu"
  RMDir "$INSTDIR\agents"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\RepoHive.lnk"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  DeleteRegKey HKLM "Software\RepoHive"
SectionEnd

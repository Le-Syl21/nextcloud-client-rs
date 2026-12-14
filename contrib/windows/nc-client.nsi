; SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
; SPDX-License-Identifier: GPL-2.0-or-later
;
; Per-user Windows installer of nc-client, ncsync and ncsyncd: no
; administrator rights, installed in %LOCALAPPDATA%\Programs\nc-client, a
; Start-menu shortcut, an entry in "Installed apps" and an uninstaller.
; The user's configuration (%APPDATA%\ncsyncd), journals and stored
; credentials are kept on uninstall, as the official client does.
;
; Built from Linux by the release workflow, from the signed executables:
;   makensis -DVERSION=0.1.0-beta.5 -DNUMVERSION=0.1.0.0 -DSRC=<folder> \
;            -DOUTFILE=<setup.exe> contrib/windows/nc-client.nsi

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!ifndef VERSION | NUMVERSION | SRC | OUTFILE
  !error "define VERSION, NUMVERSION, SRC and OUTFILE"
!endif

!define APP "nc-client"
; nc_shellext::context_menu::{CONTEXT_MENU_CLSID, CONTEXT_MENU_REGKEY_NAME}
!define CONTEXT_MENU_CLSID "{9365518D-67FF-43BB-A8FF-16CCC1DB6FB2}"
!define CONTEXT_MENU_CLSID_KEY "Software\Classes\CLSID\${CONTEXT_MENU_CLSID}"
!define CONTEXT_MENU_HANDLER_KEY "Software\Classes\AllFileSystemObjects\shellex\ContextMenuHandlers\nc-clientContextMenuHandler"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP}"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
; autostart.rs APP_ID: the toast registration (notify.rs).
!define AUMID_KEY "Software\Classes\AppUserModelId\io.github.le_syl21.nc_client"

Name "${APP}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"

VIProductVersion "${NUMVERSION}"
VIAddVersionKey /LANG=0 "ProductName" "${APP}"
VIAddVersionKey /LANG=0 "FileDescription" "${APP} installer"
VIAddVersionKey /LANG=0 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=0 "LegalCopyright" "GPL-2.0-or-later"

!include "MUI2.nsh"

; makensis runs from this folder: the icon and the wizard picture
; (written by `cargo run -p nc-gui --example app_icon -- --wizard
; wizard.bmp`) are found next to the script.
!define MUI_ICON "nc-client.ico"
!define MUI_UNICON "nc-client.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "wizard.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "wizard.bmp"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\nc-client.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

; The first is the fallback; the user's display language is picked when
; it is in the list.
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "French"
!insertmacro MUI_LANGUAGE "German"
!insertmacro MUI_LANGUAGE "Spanish"
!insertmacro MUI_LANGUAGE "Italian"
!insertmacro MUI_LANGUAGE "Dutch"
!insertmacro MUI_LANGUAGE "Polish"
!insertmacro MUI_LANGUAGE "PortugueseBR"
!insertmacro MUI_LANGUAGE "Russian"
!insertmacro MUI_LANGUAGE "Japanese"
!insertmacro MUI_LANGUAGE "SimpChinese"

; A running nc-client keeps its executable locked: ask it to close (its
; window), then end it. The engine resumes interrupted transfers.
!macro CloseClient
  nsExec::Exec 'taskkill /IM nc-client.exe'
  Pop $0
  Sleep 1500
  nsExec::Exec 'taskkill /F /IM nc-client.exe'
  Pop $0
  Sleep 500
!macroend

Section "nc-client"
  !insertmacro CloseClient
  SetOutPath "$INSTDIR"
  File "${SRC}\nc-client.exe"
  File "${SRC}\ncsync.exe"
  File "${SRC}\ncsyncd.exe"
  ; The cfapi shell extensions: Explorer's surrogate (dllhost.exe) may hold
  ; the old one, which can be renamed but not overwritten.
  Delete "$INSTDIR\nc_shellext.dll.old"
  Rename "$INSTDIR\nc_shellext.dll" "$INSTDIR\nc_shellext.dll.old"
  Delete /REBOOTOK "$INSTDIR\nc_shellext.dll.old"
  File "${SRC}\nc_shellext.dll"
  File "${SRC}\README.md"
  File "${SRC}\CHANGELOG.md"
  File "${SRC}\LICENSE"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\nc-client.exe"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Le-Syl21"
  WriteRegStr HKCU "${UNINST_KEY}" "URLInfoAbout" "https://github.com/Le-Syl21/nextcloud-client-rs"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\nc-client.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ; The nc:// links of the server's web interface ("Edit locally"), as
  ; upstream's Nextcloud.wxs (for this user only, like the rest).
  WriteRegStr HKCU "Software\Classes\nc" "" "URL:${APP} Protocol"
  WriteRegStr HKCU "Software\Classes\nc" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\nc\DefaultIcon" "" "$INSTDIR\nc-client.exe"
  WriteRegStr HKCU "Software\Classes\nc\shell\open\command" "" '"$INSTDIR\nc-client.exe" "%1"'
  ; The Explorer context menu handler (nc_shellext::context_menu, upstream's
  ; NCContextMenu that its MSI registers): the same keys as the DLL's
  ; DllRegisterServer, for this user.
  WriteRegStr HKCU "${CONTEXT_MENU_CLSID_KEY}" "" "nc-client context menu handler"
  WriteRegStr HKCU "${CONTEXT_MENU_CLSID_KEY}\InprocServer32" "" "$INSTDIR\nc_shellext.dll"
  WriteRegStr HKCU "${CONTEXT_MENU_CLSID_KEY}\InprocServer32" "ThreadingModel" "Apartment"
  WriteRegStr HKCU "${CONTEXT_MENU_HANDLER_KEY}" "" "${CONTEXT_MENU_CLSID}"
  SectionGetSize 0 $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" $0
SectionEnd

Section "Uninstall"
  !insertmacro CloseClient
  Delete "$INSTDIR\nc-client.exe"
  Delete "$INSTDIR\ncsync.exe"
  Delete "$INSTDIR\ncsyncd.exe"
  Delete /REBOOTOK "$INSTDIR\nc_shellext.dll"
  Delete /REBOOTOK "$INSTDIR\nc_shellext.dll.old"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\CHANGELOG.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"

  ; "Launch at startup", only when it starts this copy (autostart.rs).
  ReadRegStr $0 HKCU "${RUN_KEY}" "${APP}"
  StrCmp $0 '"$INSTDIR\nc-client.exe" --background' 0 +2
    DeleteRegValue HKCU "${RUN_KEY}" "${APP}"

  ; The toast registration and the icon it points at (notify.rs).
  DeleteRegKey HKCU "${AUMID_KEY}"
  Delete "$LOCALAPPDATA\nc-client\app-icon.png"
  RMDir "$LOCALAPPDATA\nc-client"

  DeleteRegKey HKCU "${UNINST_KEY}"
  ; The shell extension classes (nc_shellext::*_CLSID, APPID), which the
  ; client removes itself when its last virtual files folder goes.
  DeleteRegKey HKCU "Software\Classes\CLSID\{A49F0300-F7B6-4334-B2A0-8E0D9B8E4775}"
  DeleteRegKey HKCU "Software\Classes\CLSID\{38032A4A-6E18-4D97-8FDF-93306A0A14FA}"
  DeleteRegKey HKCU "Software\Classes\AppID\{A795B619-0391-4856-9DC4-71033EF7B68C}"
  DeleteRegKey HKCU "${CONTEXT_MENU_CLSID_KEY}"
  DeleteRegKey HKCU "${CONTEXT_MENU_HANDLER_KEY}"
  ; Only our own handler: another client may have registered nc:// since.
  ReadRegStr $0 HKCU "Software\Classes\nc\shell\open\command" ""
  StrCmp $0 '"$INSTDIR\nc-client.exe" "%1"' 0 +2
    DeleteRegKey HKCU "Software\Classes\nc"
SectionEnd

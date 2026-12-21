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
;            -DOUTFILE=<setup.exe> -DWINFSP_MSI=<winfsp.msi> \
;            contrib/windows/nc-client.nsi
;
; WINFSP_MSI is the official WinFsp installer, unmodified (its licence's
; FLOSS exception allows shipping it, with the notice below shown to the
; user). It is an optional component, off by default: it installs a
; driver for the whole machine, so Windows asks for administrator rights
; for it alone. Only `ncsync mount` needs it.

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user

!ifndef VERSION | NUMVERSION | SRC | OUTFILE | WINFSP_MSI
  !error "define VERSION, NUMVERSION, SRC, OUTFILE and WINFSP_MSI"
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
; Where the WinFsp installer records itself (nc_mount::win::load_winfsp).
!define WINFSP_KEY "SOFTWARE\WinFsp"
!define WINFSP_NOTICE "WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos, https://github.com/winfsp/winfsp"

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
; The list then spans the page's width, so a component's name is not cut
; ("already installed"), and WinFsp's notice goes in the text above it,
; always shown in full (the side description box is too narrow for its
; URL, which it clips).
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_COMPONENTSPAGE_TEXT_TOP "$(ComponentsTop)"
!define MUI_FINISHPAGE_RUN "$INSTDIR\nc-client.exe"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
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

; Texts of the components page. ComponentsTop ends with the notice that
; WinFsp's licence asks to show; the descriptions fit the two lines of the
; small description box.
LangString WinFspName ${LANG_ENGLISH} "Drive mount (WinFsp)"
LangString WinFspPresent ${LANG_ENGLISH} "Drive mount (WinFsp, already installed)"
LangString ClientDesc ${LANG_ENGLISH} "The client, ncsync and the sync service, for this user only."
LangString ComponentsTop ${LANG_ENGLISH} "Drive mount installs WinFsp for the whole computer: Windows asks for administrator rights. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_ENGLISH} "Only for ncsync mount: a remote folder shown as a drive, with no local copy."
LangString WinFspFailed ${LANG_ENGLISH} "WinFsp was not installed. ncsync mount will say so; you can install it later from https://winfsp.dev/rel/"
LangString WinFspName ${LANG_FRENCH} "Montage de lecteur (WinFsp)"
LangString WinFspPresent ${LANG_FRENCH} "Montage de lecteur (WinFsp, déjà installé)"
LangString ClientDesc ${LANG_FRENCH} "Le client, ncsync et le service de synchronisation, pour cet utilisateur seulement."
LangString ComponentsTop ${LANG_FRENCH} "Le montage de lecteur installe WinFsp pour tout l'ordinateur : Windows demande les droits administrateur. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_FRENCH} "Seulement pour ncsync mount : un dossier distant vu comme un lecteur, sans copie locale."
LangString WinFspFailed ${LANG_FRENCH} "WinFsp n'a pas été installé. ncsync mount le signalera ; vous pourrez l'installer plus tard depuis https://winfsp.dev/rel/"
LangString WinFspName ${LANG_GERMAN} "Laufwerk einbinden (WinFsp)"
LangString WinFspPresent ${LANG_GERMAN} "Laufwerk einbinden (WinFsp, bereits installiert)"
LangString ClientDesc ${LANG_GERMAN} "Der Client, ncsync und der Synchronisationsdienst, nur für diesen Benutzer."
LangString ComponentsTop ${LANG_GERMAN} "Laufwerk einbinden installiert WinFsp für den ganzen Computer: Windows fragt nach Administratorrechten. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_GERMAN} "Nur für ncsync mount: ein entfernter Ordner als Laufwerk, ohne lokale Kopie."
LangString WinFspFailed ${LANG_GERMAN} "WinFsp wurde nicht installiert. ncsync mount weist darauf hin; Sie können es später von https://winfsp.dev/rel/ installieren"
LangString WinFspName ${LANG_SPANISH} "Montaje de unidad (WinFsp)"
LangString WinFspPresent ${LANG_SPANISH} "Montaje de unidad (WinFsp, ya instalado)"
LangString ClientDesc ${LANG_SPANISH} "El cliente, ncsync y el servicio de sincronización, solo para este usuario."
LangString ComponentsTop ${LANG_SPANISH} "Montaje de unidad instala WinFsp para todo el equipo: Windows pide permisos de administrador. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_SPANISH} "Solo para ncsync mount: una carpeta remota vista como unidad, sin copia local."
LangString WinFspFailed ${LANG_SPANISH} "WinFsp no se instaló. ncsync mount lo indicará; puede instalarlo más tarde desde https://winfsp.dev/rel/"
LangString WinFspName ${LANG_ITALIAN} "Montaggio unità (WinFsp)"
LangString WinFspPresent ${LANG_ITALIAN} "Montaggio unità (WinFsp, già installato)"
LangString ClientDesc ${LANG_ITALIAN} "Il client, ncsync e il servizio di sincronizzazione, solo per questo utente."
LangString ComponentsTop ${LANG_ITALIAN} "Montaggio unità installa WinFsp per tutto il computer: Windows chiede i diritti di amministratore. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_ITALIAN} "Solo per ncsync mount: una cartella remota vista come unità, senza copia locale."
LangString WinFspFailed ${LANG_ITALIAN} "WinFsp non è stato installato. ncsync mount lo segnalerà; potrà installarlo più tardi da https://winfsp.dev/rel/"
LangString WinFspName ${LANG_DUTCH} "Station koppelen (WinFsp)"
LangString WinFspPresent ${LANG_DUTCH} "Station koppelen (WinFsp, al geïnstalleerd)"
LangString ClientDesc ${LANG_DUTCH} "De client, ncsync en de synchronisatiedienst, alleen voor deze gebruiker."
LangString ComponentsTop ${LANG_DUTCH} "Station koppelen installeert WinFsp voor de hele computer: Windows vraagt om beheerdersrechten. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_DUTCH} "Alleen voor ncsync mount: een externe map als station, zonder lokale kopie."
LangString WinFspFailed ${LANG_DUTCH} "WinFsp is niet geïnstalleerd. ncsync mount meldt dit; u kunt het later installeren via https://winfsp.dev/rel/"
LangString WinFspName ${LANG_POLISH} "Montowanie dysku (WinFsp)"
LangString WinFspPresent ${LANG_POLISH} "Montowanie dysku (WinFsp, już zainstalowany)"
LangString ClientDesc ${LANG_POLISH} "Klient, ncsync i usługa synchronizacji, tylko dla tego użytkownika."
LangString ComponentsTop ${LANG_POLISH} "Montowanie dysku instaluje WinFsp dla całego komputera: Windows poprosi o uprawnienia administratora. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_POLISH} "Tylko dla ncsync mount: zdalny folder widoczny jako dysk, bez kopii lokalnej."
LangString WinFspFailed ${LANG_POLISH} "WinFsp nie został zainstalowany. ncsync mount to zgłosi; można go zainstalować później z https://winfsp.dev/rel/"
LangString WinFspName ${LANG_PORTUGUESEBR} "Montagem de unidade (WinFsp)"
LangString WinFspPresent ${LANG_PORTUGUESEBR} "Montagem de unidade (WinFsp, já instalado)"
LangString ClientDesc ${LANG_PORTUGUESEBR} "O cliente, o ncsync e o serviço de sincronização, só para este usuário."
LangString ComponentsTop ${LANG_PORTUGUESEBR} "Montagem de unidade instala o WinFsp para todo o computador: o Windows pede permissões de administrador. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_PORTUGUESEBR} "Só para o ncsync mount: uma pasta remota vista como unidade, sem cópia local."
LangString WinFspFailed ${LANG_PORTUGUESEBR} "O WinFsp não foi instalado. O ncsync mount vai avisar; você pode instalá-lo depois em https://winfsp.dev/rel/"
LangString WinFspName ${LANG_RUSSIAN} "Подключение диска (WinFsp)"
LangString WinFspPresent ${LANG_RUSSIAN} "Подключение диска (WinFsp, уже установлен)"
LangString ClientDesc ${LANG_RUSSIAN} "Клиент, ncsync и служба синхронизации, только для этого пользователя."
LangString ComponentsTop ${LANG_RUSSIAN} "Подключение диска устанавливает WinFsp для всего компьютера: Windows запросит права администратора. ${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_RUSSIAN} "Только для ncsync mount: удалённая папка как диск, без локальной копии."
LangString WinFspFailed ${LANG_RUSSIAN} "WinFsp не установлен. ncsync mount сообщит об этом; его можно установить позже с https://winfsp.dev/rel/"
LangString WinFspName ${LANG_JAPANESE} "ドライブのマウント (WinFsp)"
LangString WinFspPresent ${LANG_JAPANESE} "ドライブのマウント (WinFsp、インストール済み)"
LangString ClientDesc ${LANG_JAPANESE} "クライアント、ncsync、同期サービス（このユーザーのみ）。"
LangString ComponentsTop ${LANG_JAPANESE} "ドライブのマウントは WinFsp をコンピューター全体にインストールします。Windows が管理者権限を求めます。${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_JAPANESE} "ncsync mount 専用：ローカルにコピーせず、リモートフォルダーをドライブとして表示します。"
LangString WinFspFailed ${LANG_JAPANESE} "WinFsp はインストールされませんでした。ncsync mount がその旨を表示します。後で https://winfsp.dev/rel/ からインストールできます"
LangString WinFspName ${LANG_SIMPCHINESE} "驱动器挂载 (WinFsp)"
LangString WinFspPresent ${LANG_SIMPCHINESE} "驱动器挂载 (WinFsp，已安装)"
LangString ClientDesc ${LANG_SIMPCHINESE} "客户端、ncsync 和同步服务，仅限当前用户。"
LangString ComponentsTop ${LANG_SIMPCHINESE} "驱动器挂载会为整台计算机安装 WinFsp：Windows 会请求管理员权限。${WINFSP_NOTICE}"
LangString WinFspDesc ${LANG_SIMPCHINESE} "仅供 ncsync mount 使用：将远程文件夹显示为驱动器，不保留本地副本。"
LangString WinFspFailed ${LANG_SIMPCHINESE} "WinFsp 未安装。ncsync mount 会提示；以后可从 https://winfsp.dev/rel/ 安装"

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

Section "nc-client" SecClient
  SectionIn RO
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

; The WinFsp installer, unmodified, run by msiexec: Windows asks for
; administrator rights then (its package is for the whole machine). Whether
; it worked is read back from the registry, not from msiexec's exit code,
; so a declined prompt or a failure only leaves `ncsync mount` saying what
; is missing, as without this component.
Section /o "$(WinFspName)" SecWinFsp
  Call WinFspInstalled
  Pop $0
  StrCmp $0 "" 0 winfsp_done
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File "/oname=winfsp.msi" "${WINFSP_MSI}"
  DetailPrint "msiexec /i winfsp.msi"
  ExecWait '"$SYSDIR\msiexec.exe" /i "$PLUGINSDIR\winfsp.msi" /passive /norestart' $1
  DetailPrint "msiexec: $1"
  ; 3010: installed, Windows wants a restart.
  StrCmp $1 "3010" 0 +2
    SetRebootFlag true
  Call WinFspInstalled
  Pop $0
  StrCmp $0 "" 0 winfsp_done
    MessageBox MB_OK|MB_ICONEXCLAMATION "$(WinFspFailed)" /SD IDOK
  winfsp_done:
  SetOutPath "$INSTDIR"
SectionEnd

; Pushes WinFsp's install folder, or "" when it is not installed. The MSI
; is 32-bit: its key is under WOW6432Node, which the 32-bit view reads.
Function WinFspInstalled
  SetRegView 32
  ReadRegStr $0 HKLM "${WINFSP_KEY}" "InstallDir"
  StrCmp $0 "" 0 +3
    SetRegView 64
    ReadRegStr $0 HKLM "${WINFSP_KEY}" "InstallDir"
  SetRegView 32
  Push $0
FunctionEnd

; Already there: nothing to offer.
Function .onInit
  Call WinFspInstalled
  Pop $0
  StrCmp $0 "" +3
    SectionSetFlags ${SecWinFsp} ${SF_RO}
    SectionSetText ${SecWinFsp} "$(WinFspPresent)"
FunctionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecClient} "$(ClientDesc)"
  !insertmacro MUI_DESCRIPTION_TEXT ${SecWinFsp} "$(WinFspDesc)"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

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

; Crochets de l'installeur NSIS de Tauri (bundle.windows.nsis.installerHooks).
;
; 1. Passage depuis la version Electron (jusqu'à la 1.22). electron-updater télécharge cet installeur et le lance
;    avec « --updated /S », plus « --force-run » quand l'utilisateur a cliqué sur Installer. L'ancienne version est
;    désinstallée comme lors d'une mise à jour Electron ordinaire : données de l'app, tâches planifiées et réglages
;    de VALORANT restent en place. Le démarrage avec Windows, les raccourcis et les épinglages suivent le nouvel
;    exécutable.
; 2. Désinstallation réelle : ce que la résolution étirée a posé hors du dossier de l'app est retiré, comme le
;    faisait build/installer.nsh pour la version Electron.
;
; Inclus avant les variables et les macros de Tauri : les fonctions d'ici n'utilisent que les leurs. Les macros
; NSIS_HOOK_* sont développées plus loin, là où tout est déclaré.

!define PG_ELECTRON_GUID "376abf0b-da84-58ca-85ea-051e8c456408"
!define PG_ELECTRON_UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PG_ELECTRON_GUID}"
!define PG_ELECTRON_KEY "Software\${PG_ELECTRON_GUID}"
!define PG_ELECTRON_EXE "Precise Gunplay.exe"
!define PG_ELECTRON_UNINSTALLER "Uninstall Precise Gunplay.exe"
!define PG_SHORTCUT "Precise Gunplay.lnk"
!define PG_PINNED "$APPDATA\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"
!define PG_LOGIN_NAME "com.nouss.precisegunplay"
!define PG_RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define PG_APPROVED_KEY "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"

Var PgArgs
Var PgTmp
Var PgUpdated   ; 1 : lancé par electron-updater
Var PgPassive   ; 1 : mode passif (/P), sans question
Var PgAllUsers  ; 1 : l'installation Electron traitée est celle « pour tous les utilisateurs »
Var PgMigrated  ; 1 : une installation Electron a été retirée
Var PgOldExe    ; exécutable Electron retiré
Var PgLogin     ; commande de démarrage avec Windows trouvée avant l'installation
Var PgDesktop   ; 1 : un raccourci existait sur le Bureau avant l'installation
Var PgBanner    ; 1 : fenêtre « Mise à jour… » affichée
Var PgFind
Var PgName

; Installeur avec fenêtre. electron-updater le lance sans /S pour un nouvel essai après un échec, ou quand
; l'ancienne version est installée pour tous les utilisateurs : il est relancé en mode passif (progression seule,
; sans assistant). Les programmes qu'il lance (désinstallation avant une réinstallation) sont marqués : ils ne
; retirent ni les tâches planifiées ni le démarrage avec Windows.
!define MUI_CUSTOMFUNCTION_GUIINIT PgGuiInit
Function PgGuiInit
  Push $R0
  Push $R1
  System::Call 'kernel32::SetEnvironmentVariable(t "PG_SETUP", t "1")'
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "--updated" $R1
  ${IfNot} ${Errors}
    ClearErrors
    ${GetOptions} $R0 "/P" $R1
    ${If} ${Errors}
      Exec '"$EXEPATH" /P $R0'
      Quit
    ${EndIf}
  ${EndIf}
  Pop $R1
  Pop $R0
FunctionEnd

; Attend la fermeture de la version Electron : electron-updater vient de lancer cet installeur et la ferme, en
; remettant d'abord l'écran en place si la résolution étirée était active. Fermée de force au bout de 10 s
; (3 s quand l'installeur est lancé à la main, après avoir prévenu avec l'assistant), comme le faisait son propre
; installeur.
Function PgCloseElectron
  Push $R0
  Push $R1
  Push $R2
  nsis_tauri_utils::FindProcessCurrentUser "${PG_ELECTRON_EXE}"
  Pop $R0
  ${If} $R0 = 0
    StrCpy $R2 100
    ${If} $PgUpdated <> 1
      StrCpy $R2 30
      ${IfNot} ${Silent}
      ${AndIf} $PgPassive <> 1
        MessageBox MB_OKCANCEL|MB_ICONINFORMATION "Precise Gunplay est ouvert : il va être fermé pour installer la nouvelle version." IDOK pgCloseOk
        Abort
        pgCloseOk:
      ${EndIf}
    ${EndIf}
    StrCpy $R1 0
    ${Do}
      Sleep 100
      nsis_tauri_utils::FindProcessCurrentUser "${PG_ELECTRON_EXE}"
      Pop $R0
      ${If} $R0 <> 0
        ${Break}
      ${EndIf}
      IntOp $R1 $R1 + 1
      ${If} $R1 >= $R2
        nsis_tauri_utils::KillProcessCurrentUser "${PG_ELECTRON_EXE}"
        Pop $R0
        Sleep 500
        ${Break}
      ${EndIf}
    ${Loop}
  ${EndIf}
  Pop $R2
  Pop $R1
  Pop $R0
FunctionEnd

; Retire la version Electron enregistrée dans le contexte courant (SetShellVarContext current ou all).
Function PgRemoveElectron
  Push $R0
  Push $R1
  Push $R2
  Push $R3
  ReadRegStr $R0 SHCTX "${PG_ELECTRON_UNINSTKEY}" "UninstallString"
  ${If} $R0 != ""
    ReadRegStr $R1 SHCTX "${PG_ELECTRON_KEY}" "InstallLocation"
    ${If} $R1 == ""
      ; « "C:\…\Uninstall Precise Gunplay.exe" /currentuser » : dossier du désinstalleur.
      StrCpy $R2 $R0 "" 1
      ${StrLoc} $R3 $R2 '"' ">"
      StrCpy $R2 $R2 $R3
      ${GetParent} $R2 $R1
    ${EndIf}
    ${If} $R1 != ""
    ${AndIf} ${FileExists} "$R1\${PG_ELECTRON_UNINSTALLER}"
      Call PgCloseElectron
      ; Désinstalleur copié hors du dossier qu'il supprime et lancé comme pour une mise à jour Electron :
      ; « --updated » garde les données de l'app et saute le retrait des tâches planifiées.
      InitPluginsDir
      CopyFiles /SILENT /FILESONLY "$R1\${PG_ELECTRON_UNINSTALLER}" "$PLUGINSDIR\pg-electron-uninstall.exe"
      ${If} $PgAllUsers = 1
        ; Installée dans Program Files : Windows demande l'autorisation.
        ExecShellWait "runas" "$PLUGINSDIR\pg-electron-uninstall.exe" "/S /KEEP_APP_DATA /allusers --updated _?=$R1" SW_HIDE
      ${Else}
        ; Raccourcis gardés : supprimés, ils seraient aussi détachés de la barre des tâches. Ils sont redirigés
        ; vers le nouvel exécutable après l'installation.
        StrCpy $R2 ""
        ReadRegStr $R3 SHCTX "${PG_ELECTRON_KEY}" "KeepShortcuts"
        ${If} $R3 == "true"
          StrCpy $R2 " --keep-shortcuts"
        ${EndIf}
        ExecWait '"$PLUGINSDIR\pg-electron-uninstall.exe" /S /KEEP_APP_DATA /currentuser --updated$R2 _?=$R1'
      ${EndIf}
      Delete "$PLUGINSDIR\pg-electron-uninstall.exe"
      ${IfNot} ${FileExists} "$R1\${PG_ELECTRON_EXE}"
        StrCpy $PgMigrated 1
        StrCpy $PgOldExe "$R1\${PG_ELECTRON_EXE}"
        RMDir "$R1"
      ${EndIf}
    ${EndIf}
  ${EndIf}
  Pop $R3
  Pop $R2
  Pop $R1
  Pop $R0
FunctionEnd

!macro NSIS_HOOK_PREINSTALL
  ${GetParameters} $PgArgs
  StrCpy $PgUpdated 0
  ClearErrors
  ${GetOptions} $PgArgs "--updated" $PgTmp
  ${IfNot} ${Errors}
    StrCpy $PgUpdated 1
  ${EndIf}
  StrCpy $PgPassive 0
  ClearErrors
  ${GetOptions} $PgArgs "/P" $PgTmp
  ${IfNot} ${Errors}
    StrCpy $PgPassive 1
  ${EndIf}

  ; Mise à jour silencieuse depuis Electron : sans fenêtre, on croirait l'app plantée et on risquerait de la
  ; relancer pendant le remplacement.
  StrCpy $PgBanner 0
  ${If} $PgUpdated = 1
  ${AndIf} ${Silent}
    ClearErrors
    ${GetOptions} $PgArgs "--force-run" $PgTmp
    ${If} ${Errors}
      Banner::show /set 76 "Mise à jour de Precise Gunplay…" " "
    ${Else}
      Banner::show /set 76 "Mise à jour de Precise Gunplay…" "L'app va se relancer automatiquement."
    ${EndIf}
    StrCpy $PgBanner 1
  ${EndIf}

  ReadRegStr $PgLogin HKCU "${PG_RUN_KEY}" "${PG_LOGIN_NAME}"
  StrCpy $PgDesktop 0
  ${If} ${FileExists} "$DESKTOP\${PG_SHORTCUT}"
    StrCpy $PgDesktop 1
  ${EndIf}

  StrCpy $PgMigrated 0
  StrCpy $PgAllUsers 0
  Call PgRemoveElectron
  StrCpy $PgAllUsers 1
  SetShellVarContext all
  Call PgRemoveElectron
  SetShellVarContext current
!macroend

; Raccourci de la version Electron redirigé vers le nouvel exécutable : cible, dossier de travail et icône. Son
; identifiant d'application est déjà celui de la nouvelle version.
!macro PgRetargetShortcut lnk
  !insertmacro IsShortcutTarget "${lnk}" "$PgOldExe"
  Pop $PgTmp
  ${If} $PgTmp = 1
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
    ${If} $0 P<> 0
      ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
      ${If} $1 P<> 0
        Push "${lnk}"
        ${IPersistFile::Load} $1 '(s, ${STGM_READWRITE})'
        Push "$INSTDIR\${MAINBINARYNAME}.exe"
        ${IShellLink::SetPath} $0 '(s)'
        Push "$INSTDIR"
        ${IShellLink::SetWorkingDirectory} $0 '(s)'
        Push "$INSTDIR\${MAINBINARYNAME}.exe"
        ${IShellLink::SetIconLocation} $0 '(s,0)'
        Push "${lnk}"
        ${IPersistFile::Save} $1 '(s,1)'
        ${IUnknown::Release} $1 ""
      ${EndIf}
      ${IUnknown::Release} $0 ""
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ${If} $PgMigrated = 1
    ${If} $PgLogin != ""
      WriteRegStr HKCU "${PG_RUN_KEY}" "${PG_LOGIN_NAME}" '"$INSTDIR\${MAINBINARYNAME}.exe"'
    ${EndIf}
    ; Sans assistant, Tauri pose un raccourci sur le Bureau : seulement si la version Electron en avait un.
    ${If} $PgDesktop = 0
      ${If} $PassiveMode = 1
      ${OrIf} ${Silent}
        Delete "$DESKTOP\${PG_SHORTCUT}"
      ${EndIf}
    ${EndIf}
    !insertmacro PgRetargetShortcut "$DESKTOP\${PG_SHORTCUT}"
    !insertmacro PgRetargetShortcut "$SMPROGRAMS\${PG_SHORTCUT}"
    ClearErrors
    FindFirst $PgFind $PgName "${PG_PINNED}\*.lnk"
    ${DoWhile} $PgName != ""
      !insertmacro PgRetargetShortcut "${PG_PINNED}\$PgName"
      FindNext $PgFind $PgName
    ${Loop}
    FindClose $PgFind
    System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  ${EndIf}

  ${If} $PgBanner = 1
    Banner::destroy
  ${EndIf}

  ; electron-updater demande la relance de l'app quand l'utilisateur a cliqué sur Installer.
  ClearErrors
  ${GetOptions} $PgArgs "--force-run" $PgTmp
  ${IfNot} ${Errors}
    nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
  ${EndIf}
!macroend

; Désinstallation réelle (ni mise à jour, ni désinstallation lancée par un installeur avant de réinstaller).
!macro NSIS_HOOK_POSTUNINSTALL
  ReadEnvStr $PgTmp PG_SETUP
  ${If} $UpdateMode <> 1
  ${AndIf} $PgTmp != "1"
    Push $R0
    Push $R1
    Push $R2
    ; Réglages vidéo de VALORANT : la lecture seule est retirée, seulement si c'est l'app qui la maintient
    ; (fonction activée avec le réglage automatique). Posée à la main par le joueur, elle reste.
    nsExec::Exec `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "try { $$s = (Get-Content -Raw -LiteralPath (Join-Path $$env:APPDATA 'Precise Gunplay\settings.json') | ConvertFrom-Json).stretch; if ($$s.enabled -and $$s.gameConfig) { Get-ChildItem -LiteralPath (Join-Path $$env:LOCALAPPDATA 'VALORANT\Saved\Config') -Recurse -Filter GameUserSettings.ini | ForEach-Object { $$_.IsReadOnly = $$false } } } catch { }"`
    Pop $R1

    ; Dossier ProgramData demandé à Windows (CSIDL_COMMON_APPDATA = 0x23), pas lu dans une variable
    ; d'environnement : il part ensuite dans une commande élevée.
    StrCpy $R2 ""
    System::Call 'shell32::SHGetFolderPathW(p 0, i 0x23, p 0, i 0, w .R2)'
    ${If} $R2 != ""
    ${AndIf} ${FileExists} "$R2\Precise Gunplay\monitors.ps1"
      ; Écrans que l'app aurait laissés désactivés : réactivés avant de retirer la tâche qui sait le faire.
      nsExec::Exec `"$SYSDIR\schtasks.exe" /run /tn "\Precise Gunplay\Ecrans on"`
      Pop $R1
      MessageBox MB_YESNO|MB_ICONQUESTION "Precise Gunplay a créé deux tâches planifiées pour la résolution étirée. Cliquez sur Oui pour les supprimer aussi. Windows vous demandera alors une autorisation." /SD IDNO IDNO pgKeepTasks
        Sleep 3000
        ; Fichiers nommés un par un, puis dossier supprimé seulement s'il est vide : jamais de suppression
        ; récursive avec des droits élevés dans un dossier qu'un autre compte a pu préparer.
        ExecShellWait "runas" "$SYSDIR\cmd.exe" `/c $SYSDIR\schtasks.exe /delete /tn "\Precise Gunplay\Ecrans off" /f & $SYSDIR\schtasks.exe /delete /tn "\Precise Gunplay\Ecrans on" /f & del /f /q "$R2\Precise Gunplay\monitors.ps1" "$R2\Precise Gunplay\monitors-state.json" "$R2\Precise Gunplay\monitors-result.json" "$R2\Precise Gunplay\monitors-target.json" "$R2\Precise Gunplay\install.json" & rd "$R2\Precise Gunplay"` SW_HIDE
      pgKeepTasks:
    ${EndIf}

    ; L'app ne démarre plus avec Windows.
    DeleteRegValue HKCU "${PG_RUN_KEY}" "${PG_LOGIN_NAME}"
    DeleteRegValue HKCU "${PG_APPROVED_KEY}" "${PG_LOGIN_NAME}"

    ; « Supprimer les données de l'application » : réglages, stats et caches de l'app.
    ${If} $DeleteAppDataCheckboxState = 1
      RMDir /r "$APPDATA\Precise Gunplay"
    ${EndIf}
    Pop $R2
    Pop $R1
    Pop $R0
  ${EndIf}
!macroend

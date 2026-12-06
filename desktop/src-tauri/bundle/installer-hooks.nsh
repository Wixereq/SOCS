; The recording engine (socs.exe) keeps running after the window closes, which would
; lock its files. Ask it to quit, then make sure it is gone before files change.
!macro SOCS_STOP_ENGINE
  IfFileExists "$INSTDIR\socs.exe" 0 +3
    nsExec::Exec '"$INSTDIR\socs.exe" quit'
    Sleep 1000
  nsExec::Exec 'taskkill /F /T /IM socs.exe'
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro SOCS_STOP_ENGINE
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro SOCS_STOP_ENGINE
!macroend

; Tauri's "Delete the application data" option clears only the folders named after the
; bundle identifier. SOCS keeps its settings and runtime files under SOCS\ instead.
; Saved clips (Videos\SOCS) are never touched.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    RMDir /r "$APPDATA\SOCS"
    RMDir /r "$LOCALAPPDATA\SOCS"
  ${EndIf}
!macroend

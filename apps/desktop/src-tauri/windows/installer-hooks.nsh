; NSIS hooks (bundle.windows.nsis.installerHooks in tauri.conf.json).
;
; The app adds "Send with Lightning" to Explorer's menu itself, at every start
; (src/win_context_menu.rs). Removing the app removes the entry, so Explorer does not keep
; offering a program that is gone. An update also runs the uninstaller (with /UPDATE, which
; Tauri's template turns into $UpdateMode = 1); the entry stays then.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    DeleteRegKey HKCU "Software\Classes\*\shell\LightningSend"
    DeleteRegKey HKCU "Software\Classes\Directory\shell\LightningSend"
  ${EndIf}
!macroend

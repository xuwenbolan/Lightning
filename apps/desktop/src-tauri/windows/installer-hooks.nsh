; NSIS hooks (bundle.windows.nsis.installerHooks in tauri.conf.json).
;
; The app adds "Send with Lightning" to Explorer's menu itself, at every start
; (src/win_context_menu.rs). Removing the app removes the entry, so Explorer does not keep
; offering a program that is gone. An update that runs the uninstaller gets it back at the
; next start.
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\*\shell\LightningSend"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\LightningSend"
!macroend

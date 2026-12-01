; Extra steps of the Windows (NSIS) installer, see bundle.windows.nsis.installerHooks in tauri.windows.conf.json.

; Take the virtual camera ("LensPipe Camera") out of the user's camera list. Without this, the registration
; would keep pointing at a driver file that no longer exists.
!macro NSIS_HOOK_PREUNINSTALL
  IfFileExists "$INSTDIR\lenspipe-vcam.exe" 0 +2
    nsExec::Exec '"$INSTDIR\lenspipe-vcam.exe" uninstall'
!macroend

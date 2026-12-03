; p2p-net NSIS installer hooks (ticket 061, SPEC §18.8.4/§18.8.5).
;
; Included by nsis/installer.nsi at the top of the script, so `TAURIDIR` is
; already defined when this file is parsed. The macro bodies are expanded
; inside the Install and Uninstall sections.

; Show the official Wintun Prebuilt Binaries License on its own page when the
; vendored copy is present. `bundle.resources` already requires the file, so a
; missing license fails the bundle before makensis runs.
!ifdef TAURIDIR
  !if /FileExists "${TAURIDIR}\third-party\wintun-LICENSE.txt"
    !define WINTUNLICENSE "${TAURIDIR}\third-party\wintun-LICENSE.txt"
  !endif
!endif

!macro NSIS_HOOK_PREINSTALL
  ; SPEC §18.8.4: never force-kill net-engine.exe. It runs elevated, so the
  ; upstream Restart Manager check reports permission denied and aborts with
  ; "stop the network in p2p-net and retry", which is exactly what we want.
  !insertmacro CheckIfAppIsRunning "$INSTDIR\net-engine.exe" "p2p-net"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\net-engine.exe" "p2p-net"

  ; SPEC §18.8.5 (ticket 061 = base uninstall): drop the application logs but
  ; never the user data. The default data directory is `$INSTDIR\data`; the
  ; uninstall section's `RMDir "$INSTDIR"` only removes an empty directory, so
  ; a populated `data` subtree survives. Thorough cleanup (`--cleanup`, driver
  ; and adapter removal) belongs to ticket 062.
  ${If} $UpdateMode <> 1
    RMDir /r "$INSTDIR\logs"
  ${EndIf}
!macroend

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

; v0.2's default TUN name (SPEC §18.6.1). The installer does not parse the
; user's `config.toml`; a user who changed `[tun] name` must run
; `net-engine --cleanup --tun-name <name>` manually. The acceptance matrix
; uses the default `p2pnet0` (SPEC §18.11.2).
!define P2PNET_TUN_NAME "p2pnet0"

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro CheckIfAppIsRunning "$INSTDIR\net-engine.exe" "p2p-net"

  ; SPEC §18.8.5 (ticket 061 = base uninstall): drop the application logs but
  ; never the user data. The default data directory is `$INSTDIR\data`; the
  ; uninstall section's `RMDir "$INSTDIR"` only removes an empty directory, so
  ; a populated `data` subtree survives.
  ;
  ; Ticket 062: offer the default-checked thorough cleanup. It launches the
  ; sidecar elevated with one UAC prompt. Cancelling that prompt is never
  ; reported as success: application files are still deleted, and the user is
  ; told how to remove the adapter/driver manually. `ExecShellWait` waits for
  ; the elevated process and sets the NSIS error flag when UAC is cancelled or
  ; the process cannot be launched (NSIS 3.02+).
  ;
  ; Silent, passive and /UPDATE uninstalls never show UI (they are used by
  ; upgrades and CI), so they skip cleanup instead of blocking on a prompt.
  ${If} $UpdateMode <> 1
    RMDir /r "$INSTDIR\logs"
  ${EndIf}

  ${If} $UpdateMode <> 1
    ${IfNot} ${Silent}
      ${If} $PassiveMode <> 1
        MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON1 "$(p2pnetThoroughCleanupPrompt)" IDNO p2pnet_cleanup_skipped
        ClearErrors
        ExecShellWait "runas" "$INSTDIR\net-engine.exe" "--cleanup --tun-name ${P2PNET_TUN_NAME}" SW_HIDE
        IfErrors p2pnet_cleanup_not_run
        ; The elevated process exited. It may have kept the shared driver for
        ; WireGuard/Tailscale, so this message never claims the driver is gone.
        MessageBox MB_ICONINFORMATION "$(p2pnetCleanupFinished)"
        Goto p2pnet_cleanup_done

        p2pnet_cleanup_not_run:
        MessageBox MB_ICONEXCLAMATION "$(p2pnetCleanupNotRun)"
        Goto p2pnet_cleanup_done

        p2pnet_cleanup_skipped:
        MessageBox MB_ICONINFORMATION "$(p2pnetCleanupSkipped)"

        p2pnet_cleanup_done:
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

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

; v0.2's default TUN name (SPEC §18.6.1). It is only a fallback: when
; HKCU\Software\p2p-net\DataDir points at a data directory containing
; config.toml, the hook passes `--config` so `--cleanup` derives the user's
; real `[tun] name` instead of assuming the default (SPEC §18.8.5).
!define P2PNET_TUN_NAME "p2pnet0"

; `ExecShellWait` cannot return the elevated child's exit code, so the engine
; writes the real outcome to --result-file and this hook reads it. Success is
; exactly `ok`; any other content (including a missing file) is reported as an
; incomplete cleanup with manual guidance, never as success.
!define P2PNET_CLEANUP_RESULT "$TEMP\p2p-net-cleanup-result.txt"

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
  ; told how to remove the adapter/driver manually.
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

        ; Resolve the TUN name from the user's configuration. The DataDir
        ; registry value is GUI-owned and preserved by uninstall
        ; (SPEC §18.6.2); a missing config.toml uses the documented default.
        StrCpy $0 ""
        StrCpy $1 "${P2PNET_TUN_NAME}"
        StrCpy $2 ""
        ReadRegStr $0 HKCU "Software\p2p-net" "DataDir"
        ${If} $0 != ""
          ${If} ${FileExists} "$0\config.toml"
            StrCpy $1 ""
            StrCpy $2 '--config "$0\config.toml"'
          ${EndIf}
        ${EndIf}

        StrCpy $3 '--cleanup --result-file "${P2PNET_CLEANUP_RESULT}"'
        ${If} $2 == ""
          StrCpy $3 '$3 --tun-name $1'
        ${Else}
          StrCpy $3 '$3 $2'
        ${EndIf}

        Delete "${P2PNET_CLEANUP_RESULT}"
        ClearErrors
        ExecShellWait "runas" "$INSTDIR\net-engine.exe" "$3" SW_HIDE
        IfErrors p2pnet_cleanup_not_run

        ; The elevated process exited. Read the result file it wrote (also on
        ; exit 16/12); an unreadable or missing file is a failure, not success.
        StrCpy $4 ""
        StrCpy $5 ""
        FileOpen $4 "${P2PNET_CLEANUP_RESULT}" r
        ${If} $4 != ""
          FileRead $4 $5
          FileClose $4
        ${EndIf}
        Delete "${P2PNET_CLEANUP_RESULT}"

        ${If} $5 == "ok"
          ; The cleanup itself succeeded, but it may have kept the shared
          ; driver for WireGuard/Tailscale; the message says so.
          MessageBox MB_ICONINFORMATION "$(p2pnetCleanupFinished)"
        ${Else}
          MessageBox MB_ICONEXCLAMATION "$(p2pnetCleanupIncomplete)"
        ${EndIf}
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

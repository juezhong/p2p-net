// Static assertions for the Windows NSIS installer (ticket 061, SPEC §18.8).
//
// These tests run on Linux and read the public packaging contract: the Tauri
// bundle configuration and the NSIS template/hooks we ship. They catch a
// missing or misplaced installer setting; they do NOT prove that a real
// `setup.exe` installs, that the directory page behaves, or that WebView2
// download works. Those need a real Windows host (SPEC §18.11.2).

import { describe, expect, it } from "vitest";
import confRaw from "../src-tauri/tauri.conf.json?raw";
import bundleRaw from "../src-tauri/tauri.bundle.conf.json?raw";
import template from "../src-tauri/nsis/installer.nsi?raw";
import hooks from "../src-tauri/nsis/installer-hooks.nsh?raw";
import englishMessages from "../src-tauri/nsis/languages/English.nsh?raw";
import chineseMessages from "../src-tauri/nsis/languages/SimpChinese.nsh?raw";

const config = JSON.parse(confRaw) as Record<string, any>;
const bundleConfig = JSON.parse(bundleRaw) as Record<string, any>;

describe("Tauri NSIS bundle configuration", () => {
  it("ships only the x64 NSIS installer for the current user", () => {
    const bundle = config.bundle;
    expect(bundle.targets).toEqual(["nsis"]);
    expect(bundle.windows.nsis.installMode).toBe("currentUser");
  });

  it("offers Simplified Chinese and English, with the GPL license page", () => {
    const nsis = config.bundle.windows.nsis;
    expect(nsis.languages).toEqual(["SimpChinese", "English"]);
    expect(config.bundle.licenseFile).toBe("../../LICENSE");
  });

  it("uses the WebView2 download bootstrapper", () => {
    expect(config.bundle.windows.webviewInstallMode).toEqual({
      type: "downloadBootstrapper",
    });
  });

  it("installs the sidecar and Wintun DLL/license beside p2p-net.exe", () => {
    // These assets only exist on a Windows build host, so they live in the
    // bundle overlay that `tauri build --config` merges in. Keeping them out
    // of tauri.conf.json lets `cargo check` run without vendored binaries.
    expect(bundleConfig.bundle.externalBin).toEqual(["binaries/net-engine"]);
    expect(bundleConfig.bundle.resources).toEqual({
      "third-party/wintun.dll": "wintun.dll",
      "third-party/wintun-LICENSE.txt": "wintun-LICENSE.txt",
      "third-party/NOTICE.txt": "NOTICE.txt",
    });
    expect(config.bundle.externalBin).toBeUndefined();
    expect(config.bundle.resources).toBeUndefined();
  });

  it("gives explicit WebView2 offline guidance and engine-stop wording", () => {
    const nsis = config.bundle.windows.nsis;
    expect(nsis.customLanguageFiles).toEqual({
      SimpChinese: "nsis/languages/SimpChinese.nsh",
      English: "nsis/languages/English.nsh",
    });
    for (const messages of [englishMessages, chineseMessages]) {
      expect(messages).toContain(
        "https://developer.microsoft.com/microsoft-edge/webview2/",
      );
      expect(messages).toContain("net-engine.exe");
      expect(messages).toContain("webview2AbortError");
      expect(messages).toContain("noPermissionToCloseApp");
    }
  });

  it("points at our patched template and hooks", () => {
    const nsis = config.bundle.windows.nsis;
    expect(nsis.template).toBe("nsis/installer.nsi");
    expect(nsis.installerHooks).toBe("nsis/installer-hooks.nsh");
  });
});

describe("NSIS template: directory page", () => {
  it("leaves the fresh-install install path empty but defaults silent/upgrade", () => {
    // The patched currentUser branch must not set a default on a fresh
    // interactive install; silent/passive/update still need a deterministic
    // default ($LOCALAPPDATA), and upgrades are restored from the registry.
    expect(template).toContain("p2pnet_keep_empty_install_dir");
    expect(template).toContain('StrCpy $INSTDIR "$LOCALAPPDATA\\${PRODUCTNAME}"');
    expect(template).toContain("Call RestorePreviousInstallLocation");
  });

  it("validates the directory page before leaving it", () => {
    expect(template).toContain(
      "MUI_PAGE_CUSTOMFUNCTION_LEAVE ValidateInstallDir",
    );
    for (const rule of [
      "p2pnetDirEmpty",
      "p2pnetDirNotAbsolute",
      "p2pnetDirRoot",
      "p2pnetDirUnc",
      "p2pnetDirProtected",
      "p2pnetDirNotWritable",
    ]) {
      expect(template).toContain(`$(${rule})`);
    }
  });

  it("checks every path rule the ticket requires", () => {
    // Non-empty, drive root, UNC, protected system locations, trial write.
    expect(template).toMatch(/StrLen \$R1 \$INSTDIR/);
    expect(template).toContain("IsUnderProtectedDir");
    expect(template).toContain(".p2p-net-write-test.tmp");
    expect(template).toContain('FileOpen $R7 "$R6" w');
  });
});

describe("NSIS hooks: engine block and base uninstall", () => {
  it("blocks install and uninstall while net-engine.exe is running", () => {
    expect(hooks).toContain("!macro NSIS_HOOK_PREINSTALL");
    expect(hooks).toContain("!macro NSIS_HOOK_PREUNINSTALL");
    const engineChecks = hooks.match(
      /CheckIfAppIsRunning "\$INSTDIR\\net-engine\.exe"/g,
    );
    expect(engineChecks).toHaveLength(2);
  });

  it("never force-kills the elevated engine", () => {
    expect(hooks).not.toMatch(/taskkill|TerminateProcess|RmForceShutdown/i);
  });

  it("removes logs but preserves the data directory on uninstall", () => {
    expect(hooks).toContain('RMDir /r "$INSTDIR\\logs"');
    // The data directory is preserved; the uninstaller must never recurse
    // into `data` or delete it.
    expect(hooks).not.toMatch(/RMDir \/r "\$INSTDIR\\data"/);
    expect(hooks).not.toMatch(/Delete "\$INSTDIR\\data/);
  });

  it("installs the Wintun license page without touching machine state", () => {
    expect(hooks).toContain("WINTUNLICENSE");
    expect(template).toContain('MUI_PAGE_LICENSE "${WINTUNLICENSE}"');
    // Our own additions must not write machine-wide state. The upstream
    // template keeps its perMachine branches behind preprocessor guards; the
    // selected mode is currentUser (asserted above), so they never run.
    expect(hooks).not.toMatch(/System32|HKLM|HKEY_LOCAL_MACHINE/i);
    expect(hooks).not.toMatch(/RequestExecutionLevel\s+admin/i);
    expect(config.bundle.windows.nsis.installMode).toBe("currentUser");
  });
});

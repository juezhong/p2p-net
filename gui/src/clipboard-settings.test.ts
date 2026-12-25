import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot } from "./model";

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules(); });

it("offers the paste-permission reset in settings, not only in diagnostics", async () => {
  const saved: AppSnapshot = {
    phase: "configured", engine: stoppedEngine(), version: "test", data_dir: "D:\\data",
    default_data_dir: "D:\\data", data_dir_error: null, config_error: null, log_dir: "logs",
    local_display_name: null, offline_reservations: [], reservations_error: null,
    config: {
      network_name: "我的网络", virtual_ip: "10.77.0.1", role: "creator",
      peer_count: 0, mtu: 1160, tun_name: "p2pnet0", peers: [],
    },
  };
  const resetClipboardPermission = vi.fn().mockResolvedValue("Reset");
  const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
  vi.doMock("./api", () => ({ api: {
    onCloseConfirmRequested: vi.fn(), onCloseIgnored: vi.fn(), onEngineChanged: vi.fn(),
    onEngineEvent: vi.fn(), onEngineInstanceChanged: vi.fn(), onEngineGap: vi.fn(),
    state: async () => saved, setWizardDirty: vi.fn(), resetClipboardPermission,
  } }));
  await import("./main");
  await vi.waitFor(() => expect(root.innerHTML).toContain("open-edit"));
  const handler = (name: string) => root.addEventListener.mock.calls.find(call => call[0] === name)![1];
  const click = (action: string) => {
    expect(root.innerHTML).toContain(`data-action="${action}"`);
    handler("click")({ target: { closest: () => ({ dataset: { action } }) } });
  };
  click("open-edit");
  expect(root.innerHTML).toContain('data-action="reset-clipboard-permission"');
  click("reset-clipboard-permission");
  await vi.waitFor(() => expect(resetClipboardPermission).toHaveBeenCalledTimes(1));
  await vi.waitFor(() => expect(root.innerHTML).toContain("成员备注未受影响"));
});

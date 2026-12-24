import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot } from "./model";

afterEach(() => vi.unstubAllGlobals());

it("creates only after confirmation, pauses and cancels settings without losing the network", async () => {
  const initial: AppSnapshot = {
    phase: "unconfigured", engine: stoppedEngine(), version: "test", data_dir: "D:\\data",
    default_data_dir: "D:\\data", data_dir_error: null, config: null, config_error: null,
    local_display_name: null, log_dir: "D:\\logs", offline_reservations: [], reservations_error: null,
  };
  const saved: AppSnapshot = { ...initial, phase: "configured", personal_note: "原备注", config: {
    network_name: "我的网络", virtual_ip: "10.77.0.5", peer_count: 0, role: "creator",
    peers: [], mtu: 1160, tun_name: "p2pnet0",
  } };
  const createNetwork = vi.fn().mockResolvedValue(saved);
  const startNetwork = vi.fn();
  const saveSettings = vi.fn();
  const state = vi.fn().mockResolvedValueOnce(initial).mockResolvedValue(saved);
  let click!: (event: unknown) => void;
  let input!: (event: unknown) => void;
  class Field {
    dataset = { field: "creator-ip" };
    value = "10.77.0.5";
  }
  vi.stubGlobal("HTMLInputElement", Field);
  const root = {
    innerHTML: "", querySelector: () => null,
    addEventListener(name: string, handler: typeof click) {
      if (name === "click") click = handler;
      if (name === "input") input = handler;
    },
  };
  const choose = (action: string) => {
    expect(root.innerHTML).toContain(`data-action="${action}"`);
    click({ target: { closest: () => ({ dataset: { action } }) } });
  };
  vi.stubGlobal("document", { querySelector: () => root });
  vi.stubGlobal("window", { setTimeout: vi.fn() });
  vi.doMock("./api", () => ({ api: {
    onCloseConfirmRequested: vi.fn(), onCloseIgnored: vi.fn(), onEngineChanged: vi.fn(),
    onEngineEvent: vi.fn(), onEngineInstanceChanged: vi.fn(), setWizardDirty: vi.fn(),
    onEngineGap: vi.fn(), state, createNetwork, startNetwork, saveSettings,
  } }));
  await import("./main");
  await vi.waitFor(() => expect(root.innerHTML).toContain("role-join"));
  choose("role-create");
  choose("cancel-wizard");
  expect(createNetwork).not.toHaveBeenCalled();
  choose("role-create");
  expect(root.innerHTML).toContain('data-field="creator-ip"');
  expect(root.innerHTML).toContain("10.77.0.1");
  input({ target: new Field() });
  choose("complete-create");
  await vi.waitFor(() => expect(root.innerHTML).toContain("invite-after-save"));
  expect(createNetwork).toHaveBeenCalledWith("我的网络", "", "10.77.0.5");
  expect(root.innerHTML).toContain("10.77.0.5");
  choose("finish-receipt");
  expect(startNetwork).not.toHaveBeenCalled();
  choose("open-edit");
  expect(root.innerHTML).toContain("原备注");
  choose("cancel-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("start-network"));
  expect(saveSettings).not.toHaveBeenCalled();
  expect(root.innerHTML).toContain("原备注");
});

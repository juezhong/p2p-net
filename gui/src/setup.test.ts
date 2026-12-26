import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot } from "./model";

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules(); });

it("lets the joiner copy the same receipt after choosing later and visiting invitations", async () => {
  const initial: AppSnapshot = {
    phase: "unconfigured", engine: stoppedEngine(), version: "test", data_dir: "D:\\data",
    default_data_dir: "D:\\data", data_dir_error: null, config: null, config_error: null,
    local_display_name: null, log_dir: "logs", offline_reservations: [], reservations_error: null,
  };
  const assigned = "10.77.0.2";
  const receipt = "p2pack1:ONCE";
  const snapshot: AppSnapshot = { ...initial, phase: "configured", config: {
    network_name: "我的网络", virtual_ip: assigned, peer_count: 0, role: "joiner",
    peers: [], mtu: 1160, tun_name: "p2pnet0",
  } };
  const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };
  const clipboard = { writeText: vi.fn().mockRejectedValueOnce(new Error("denied")), readText: vi.fn() };
  class Input { dataset = { field: "credential" }; value = "p2pjoin1:AAAA"; }
  vi.stubGlobal("HTMLInputElement", Input);
  vi.stubGlobal("navigator", { clipboard });
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
  vi.doMock("./api", () => ({ api: {
    onCloseConfirmRequested: vi.fn(), onCloseIgnored: vi.fn(), onEngineChanged: vi.fn(),
    onEngineEvent: vi.fn(), onEngineInstanceChanged: vi.fn(), setWizardDirty: vi.fn(),
    onEngineGap: vi.fn(), state: async () => initial,
    previewJoin: async () => ({ assigned, inviter: "10.77.0.1" }),
    joinNetwork: async () => ({ snapshot, receipt }),
  } }));
  await import("./main");
  const handler = (name: string) => root.addEventListener.mock.calls.find(call => call[0] === name)![1];
  const click = (action: string) => {
    expect(root.innerHTML).toContain(`data-action="${action}"`);
    handler("click")({ target: { closest: () => ({ dataset: { action } }) } });
  };
  await vi.waitFor(() => expect(root.innerHTML).toContain("role-join"));
  click("role-join");
  handler("input")({ target: new Input() });
  await Promise.resolve();
  click("complete-join");
  await vi.waitFor(() => expect(root.innerHTML).toContain(receipt));
  click("finish-receipt");
  expect(root.innerHTML).not.toMatch(/回执|p2pack1|copy-join-receipt/);
  click("open-edit");
  expect(root.innerHTML).toContain("我的加入回执");
  click("invitation-manager");
  expect(root.innerHTML).not.toContain(receipt);
  click("finish-add-member");
  expect(root.innerHTML).not.toContain(receipt);
  click("open-edit");
  expect(root.innerHTML).toContain("关闭或刷新应用后无法找回");
  click("copy-join-receipt");
  await vi.waitFor(() => expect(root.innerHTML).toContain("手动复制"));
  expect(root.innerHTML).toContain(receipt);
  click("copy-join-receipt");
  expect(clipboard.writeText.mock.calls).toEqual([[receipt], [receipt]]);
  expect(clipboard.readText).not.toHaveBeenCalled();
});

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
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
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
  expect(root.innerHTML).not.toContain("原备注");
  choose("open-edit");
  expect(root.innerHTML).toContain("原备注");
});

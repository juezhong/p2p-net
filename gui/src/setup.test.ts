import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine } from "./model";

afterEach(() => vi.unstubAllGlobals());

it("creates only after confirmation, pauses and cancels settings without losing the network", async () => {
  const initial = { phase: "unconfigured", engine: stoppedEngine(), version: "test", data_dir: "D:\\data" };
  const saved = { ...initial, phase: "configured", personal_note: "原备注", config: {
    network_name: "我的网络", virtual_ip: "10.77.0.1", peer_count: 0, role: "creator",
  } };
  const createNetwork = vi.fn().mockResolvedValue(saved);
  const startNetwork = vi.fn();
  const saveSettings = vi.fn();
  const state = vi.fn().mockResolvedValueOnce(initial).mockResolvedValue(saved);
  let click!: (event: unknown) => void;
  const root = {
    innerHTML: "", querySelector: () => null,
    addEventListener(name: string, handler: typeof click) {
      if (name === "click") click = handler;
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
  choose("complete-create");
  await vi.waitFor(() => expect(root.innerHTML).toContain("invite-after-save"));
  expect(createNetwork).toHaveBeenCalledWith("我的网络", "");
  expect(root.innerHTML).toContain("10.77.0.1");
  choose("finish-receipt");
  expect(startNetwork).not.toHaveBeenCalled();
  choose("open-edit");
  expect(root.innerHTML).toContain("原备注");
  choose("cancel-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("start-network"));
  expect(saveSettings).not.toHaveBeenCalled();
  expect(root.innerHTML).toContain("原备注");
});

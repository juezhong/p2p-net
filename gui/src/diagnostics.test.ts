import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine } from "./model";

afterEach(() => vi.unstubAllGlobals());

it("keeps technical counters in diagnostics and hides stale data on a gap", async () => {
  const engine = {
    ...stoppedEngine(), phase: "running", instance_id: "instance-A", event_seq: "998877",
    status: {
      overview: "connected", peers: [{ ip: "10.77.0.2", state: "connected", actions: [],
        received_packets: 3456, sent_packets: 5678, drop_total: 6543, effective_mtu: 1160 }],
      drop_unknown_address: 111, drop_peer_offline: 222, drop_invalid: 333,
    },
  };
  const snapshot = {
    phase: "configured", engine, version: "test", log_dir: "private-logs",
    config: { network_name: "friends", virtual_ip: "10.77.0.1", tun_name: "tun", mtu: 1160 },
  };
  let gap!: () => void;
  let click!: (event: unknown) => void;
  const root = {
    innerHTML: "", querySelector: () => null,
    addEventListener(name: string, handler: typeof click) {
      if (name === "click") click = handler;
    },
  };
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
  vi.doMock("./api", () => ({ api: {
    onCloseConfirmRequested: vi.fn(), onCloseIgnored: vi.fn(), onEngineChanged: vi.fn(),
    onEngineEvent: vi.fn(), onEngineInstanceChanged: vi.fn(), setWizardDirty: vi.fn(),
    onEngineGap: (handler: typeof gap) => { gap = handler; },
    state: () => snapshot, recoverSession: () => engine,
    diagnostics: () => ({ ...snapshot, local_reservations: [] }),
  } }));
  await import("./main");
  await vi.waitFor(() => expect(root.innerHTML).toContain("friends"));
  const technical = ["instance-A", "998877", "private-logs", "3456/5678", "6543", "111 / 222 / 333"];
  for (const value of technical) expect(root.innerHTML).not.toContain(value);
  click({ target: { closest: () => ({ dataset: { action: "toggle-diagnostics" } }) } });
  await vi.waitFor(() => expect(root.innerHTML).toContain("导出诊断包"));
  for (const value of technical) expect(root.innerHTML).toContain(value);
  gap();
  expect(root.innerHTML).not.toMatch(/998877|3456|6543/);
});

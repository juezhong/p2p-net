import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type PeerRow } from "./model";

const api = vi.hoisted(() => ({
  state: vi.fn(),
  createMemberInvite: vi.fn(),
  joinMemberInvite: vi.fn(),
  submitMemberReply: vi.fn(),
  setWizardDirty: vi.fn(),
  onCloseConfirmRequested: vi.fn(),
  onCloseIgnored: vi.fn(),
  onEngineChanged: vi.fn(),
  onEngineEvent: vi.fn(),
  onEngineGap: vi.fn(),
  onEngineInstanceChanged: vi.fn(),
}));
vi.mock("./api", () => ({ api }));

const saved: AppSnapshot = {
  phase: "configured", data_dir: "D:\\net", default_data_dir: "D:\\net",
  data_dir_error: null, config_error: null, reservations_error: null,
  local_display_name: "工作电脑", version: "0.2.0", log_dir: "logs",
  config: {
    network_name: "home", virtual_ip: "10.77.0.2", role: "joiner",
    peer_count: 2, mtu: 1160, tun_name: "p2pnet0",
    peers: [{ ip: "10.77.0.1", label: null }, { ip: "10.77.0.3", label: null }],
  },
  offline_reservations: [], engine: stoppedEngine(),
};

const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };

beforeEach(async () => {
  vi.resetModules();
  vi.clearAllMocks();
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
  api.state.mockResolvedValue(saved);
  await import("./main");
  await vi.waitFor(() => expect(api.setWizardDirty).toHaveBeenCalled());
});

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

function member(ip: string, state: PeerRow["state"] = "idle"): PeerRow {
  return {
    ip, state, label: null, rtt_ms: null, sent_packets: 0, received_packets: 0,
    sent_bytes: 0, received_bytes: 0, drop_total: 0, effective_mtu: 1160,
    last_failure: null, remote_left: null, unpersisted: false,
    actions: state === "connected" ? ["disconnect"] : ["reprime"],
  };
}

function running(peers: PeerRow[]): ReturnType<typeof stoppedEngine> & { phase: "running" } {
  return {
    ...stoppedEngine(), phase: "running", instance_id: "a".repeat(32), event_seq: "1",
    status: {
      engine_state: "running", peer_total: peers.length, peers,
      peer_connected: peers.filter((peer) => peer.state === "connected").length,
      unpersisted_peers: 0, drop_unknown_address: 0, drop_peer_offline: 0,
      drop_invalid: 0, overview: "connecting",
      reservations: [],
    },
  };
}

function click(action: string, peer?: string) {
  const [, handler] = root.addEventListener.mock.calls.find(([name]) => name === "click")!;
  handler({ target: { closest: () => ({ dataset: { action, peer, rowAction: "reprime" } }) } });
}

function connect(peer: string) {
  expect(root.innerHTML).toContain(`data-peer="${peer}" data-row-action="reprime"`);
  click("row-action", peer);
}

function deliverInvite(peer: string, text: string) {
  api.onEngineEvent.mock.calls[0][0]({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text } } });
}

it("auto-copies a freshly generated INVITE and only asks the user to send it", async () => {
  const peer = "10.77.0.3";
  const invite = "p2pnet1:AAAA";
  api.onEngineChanged.mock.calls[0][0](running([member(peer)]));
  api.createMemberInvite.mockResolvedValue({ view: running([member(peer)]), error: null });
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });

  connect(peer);
  deliverInvite(peer, invite);

  await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(invite));
  expect(root.innerHTML).toContain("已复制，请发给对方。");
  expect(root.innerHTML).toContain(invite);
  expect(root.innerHTML).toContain('data-action="copy-output"');
  // Only copy: no submission or send step is entered.
  expect(api.submitMemberReply).not.toHaveBeenCalled();
  expect(api.joinMemberInvite).not.toHaveBeenCalled();
});

it("keeps manual copy as a retry when the automatic clipboard write fails", async () => {
  const peer = "10.77.0.3";
  const invite = "p2pnet1:AAAA";
  api.onEngineChanged.mock.calls[0][0](running([member(peer)]));
  api.createMemberInvite.mockResolvedValue({ view: running([member(peer)]), error: null });
  const writeText = vi.fn().mockRejectedValueOnce(new Error("denied")).mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });

  connect(peer);
  deliverInvite(peer, invite);

  await vi.waitFor(() => expect(root.innerHTML).toContain("无法写入剪贴板"));
  expect(root.innerHTML).toContain("手动复制");
  expect(root.innerHTML).toContain('data-action="copy-output"');
  expect(root.innerHTML).toContain(invite);

  click("copy-output");
  await vi.waitFor(() => expect(root.innerHTML).toContain("已复制，请发给对方。"));
  expect(writeText.mock.calls).toEqual([[invite], [invite]]);
});

it("shows the manual-copy notice when the clipboard API is missing", async () => {
  const peer = "10.77.0.3";
  const invite = "p2pnet1:AAAA";
  api.onEngineChanged.mock.calls[0][0](running([member(peer)]));
  api.createMemberInvite.mockResolvedValue({ view: running([member(peer)]), error: null });
  vi.stubGlobal("navigator", { clipboard: undefined });

  connect(peer);
  deliverInvite(peer, invite);

  await vi.waitFor(() => expect(root.innerHTML).toContain("无法写入剪贴板"));
  expect(root.innerHTML).toContain("手动复制");
  expect(root.innerHTML).toContain('data-action="copy-output"');
  expect(root.innerHTML).toContain(invite);
});

it("auto-copies a refreshed INVITE even while already showing an invite", async () => {
  const peer = "10.77.0.3";
  const first = "p2pnet1:AAAA";
  const refreshed = "p2pnet1:BBBB";
  api.onEngineChanged.mock.calls[0][0](running([member(peer)]));
  api.createMemberInvite.mockResolvedValue({ view: running([member(peer)]), error: null });
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { clipboard: { writeText } });

  connect(peer);
  deliverInvite(peer, first);
  await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(first));

  api.onEngineEvent.mock.calls[0][0]({ seq: "3", event: { PairingPrompt: { peer, kind: "invite", text: refreshed } } });
  await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(refreshed));
  expect(root.innerHTML).toContain(refreshed);
});


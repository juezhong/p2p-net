import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type EngineView, type PeerRow } from "./model";

const api = vi.hoisted(() => ({
  state: vi.fn(),
  createMemberInvite: vi.fn(),
  joinMemberInvite: vi.fn(),
  submitMemberReply: vi.fn(),
  cancelMemberPairing: vi.fn(),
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
  local_display_name: null, version: "0.2.0", log_dir: "logs",
  config: {
    network_name: "home", virtual_ip: "10.77.0.2", role: "joiner",
    peer_count: 2, mtu: 1160, tun_name: "p2pnet0",
    peers: [{ ip: "10.77.0.1", label: null }, { ip: "10.77.0.3", label: "<PC>" }],
  },
  offline_reservations: [], engine: stoppedEngine(),
};

const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };

beforeEach(async () => {
  vi.resetModules();
  vi.clearAllMocks();
  vi.stubGlobal("document", { querySelector: () => root });
  vi.stubGlobal("window", { setTimeout: vi.fn() });
  api.state.mockResolvedValue(saved);
  await import("./main");
  await vi.waitFor(() => expect(api.setWizardDirty).toHaveBeenCalled());
});

afterEach(() => { vi.unstubAllGlobals(); });

function member(ip: string, state: PeerRow["state"] = "idle"): PeerRow {
  return {
    ip, state, label: null, rtt_ms: null, sent_packets: 0, received_packets: 0,
    sent_bytes: 0, received_bytes: 0, drop_total: 0, effective_mtu: 1160,
    last_failure: null, remote_left: null, unpersisted: false,
    actions: state === "connected" ? ["disconnect"] : ["reprime"],
  };
}

function running(...peers: PeerRow[]): EngineView {
  return {
    ...stoppedEngine(), phase: "running", instance_id: "a".repeat(32), event_seq: "1",
    status: {
      engine_state: "running", peer_total: peers.length, peers,
      peer_connected: peers.filter(peer => peer.state === "connected").length,
      unpersisted_peers: 0, drop_unknown_address: 0, drop_peer_offline: 0,
      drop_invalid: 0, overview: "connecting",
      reservations: [{
        assigned: "10.77.0.4", inviter: "10.77.0.2", state: "acknowledged",
        owner: true, persisted: true, pending_broadcast: false, session: "idle",
      }],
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

function paste(field: string, value: string) {
  expect(root.innerHTML).toContain(`data-field="${field}"`);
  class Input { dataset = { field }; value = value; }
  vi.stubGlobal("HTMLInputElement", Input);
  const [, handler] = root.addEventListener.mock.calls.find(([name]) => name === "input")!;
  handler({ target: new Input() });
}

function envelope(ip: number, kind: "INV" | "REP") {
  return "p2pnet1:" + btoa(JSON.stringify({ ip, sdk: `P2PR-${kind}2-AAAA` }));
}

it("recognizes an incoming invite and lets the joiner return the generated reply once", async () => {
  const peer = "10.77.0.1";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  const invite = envelope(1, "INV");
  const reply = envelope(2, "REP");
  api.joinMemberInvite.mockResolvedValue({ view, error: null });
  click("add-member");
  paste("exchange", invite);
  expect(root.innerHTML).toContain('data-action="generate-reply"');
  expect(api.joinMemberInvite).not.toHaveBeenCalled();
  click("generate-reply");
  click("generate-reply");
  expect(api.joinMemberInvite.mock.calls).toEqual([[invite]]);
  api.onEngineEvent.mock.calls[0][0]({ seq: "2", event: { PairingPrompt: { peer, kind: "reply", text: reply } } });
  await vi.waitFor(() => expect(root.innerHTML).toContain(reply));
  const writeText = vi.fn();
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  click("copy-output");
  expect(writeText).toHaveBeenCalledWith(reply);
  expect(root.innerHTML).toContain('data-action="reply-sent"');
});

it("shows saved addresses and escaped names before start without connection actions", () => {
  expect(root.innerHTML).toContain("10.77.0.1");
  expect(root.innerHTML).toContain("10.77.0.3");
  expect(root.innerHTML).toContain("&lt;PC&gt;");
  expect(root.innerHTML).not.toContain('data-action="row-action"');
});

it("resumes a morning attempt and submits only the matching afternoon reply once that evening", async () => {
  vi.useFakeTimers({ toFake: ["Date"] });
  try {
    vi.setSystemTime(new Date("2026-12-24T08:00:00"));
    const peer = "10.77.0.3";
    const view = running(member(peer));
    const update = api.onEngineChanged.mock.calls[0][0];
    update(view);
    api.createMemberInvite.mockResolvedValue({ view, error: null });
    api.submitMemberReply.mockResolvedValue({ view, error: null });
    connect(peer);
    const deliver = api.onEngineEvent.mock.calls[0][0];
    deliver({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: envelope(2, "INV") } } });
    await vi.waitFor(() => expect(root.innerHTML).toContain("invite-sent"));
    click("invite-sent");
    paste("reply-input", envelope(1, "REP"));
    click("submit-reply");
    expect(api.submitMemberReply).not.toHaveBeenCalled();
    click("finish-add-member");
    update({ ...running(member(peer, "pairing")), event_seq: "3" });
    vi.setSystemTime(new Date("2026-12-24T15:00:00"));
    const reply = envelope(3, "REP");
    vi.setSystemTime(new Date("2026-12-24T21:00:00"));
    click("add-member");
    paste("exchange", reply);
    expect(root.innerHTML).toContain('data-action="submit-reply"');
    expect(api.submitMemberReply).not.toHaveBeenCalled();
    click("submit-reply");
    click("submit-reply");
    expect(api.submitMemberReply.mock.calls).toEqual([[peer, reply]]);
    deliver({ seq: "4", event: { PeerState: { peer, state: "connected" } } });
    update({ ...running(member(peer, "connected")), event_seq: "4" });
    expect(root.innerHTML).toContain('data-row-action="disconnect"');
  } finally {
    vi.useRealTimers();
  }
});

it("connects the selected member once, ignoring a pending invitation and unrelated prompts", async () => {
  const view = running(member("10.77.0.1"), member("10.77.0.3"));
  api.onEngineChanged.mock.calls[0][0](view);
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  connect("10.77.0.3");
  click("row-action", "10.77.0.3");
  expect(api.createMemberInvite.mock.calls).toEqual([["10.77.0.3"]]);
  await vi.waitFor(() => expect(root.innerHTML).toContain("10.77.0.3"));
  const deliver = api.onEngineEvent.mock.calls[0][0];
  deliver({ seq: "2", event: { PairingPrompt: { peer: "10.77.0.1", kind: "invite", text: "wrong" } } });
  expect(root.innerHTML).not.toContain("wrong");
  deliver({ seq: "3", event: { PairingPrompt: { peer: "10.77.0.3", kind: "invite", text: "p2pnet1:target" } } });
  expect(root.innerHTML).toContain("p2pnet1:target");
  expect(root.innerHTML).not.toContain('data-field="manual-peer"');
  const writeText = vi.fn().mockRejectedValueOnce(new Error("denied"));
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  expect(root.innerHTML).toContain('data-action="copy-output"');
  click("copy-output");
  await vi.waitFor(() => expect(root.innerHTML).toContain("手动复制"));
  click("copy-output");
  expect(writeText.mock.calls).toEqual([["p2pnet1:target"], ["p2pnet1:target"]]);
  expect(root.innerHTML).toContain('data-action="invite-sent"');
});

it("returns to the only eligible row on failure and retries without the creator", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  api.createMemberInvite.mockResolvedValueOnce({
    view: running(member(peer, "failed")),
    error: { code: "NoDirectPath", category: "transport", message_zh: "没有直连路径" },
  }).mockResolvedValue({ view, error: null });
  connect(peer);
  await vi.waitFor(() => expect(root.innerHTML).toContain("没有直连路径"));
  expect(root.innerHTML).toContain('data-row-action="reprime">重试');
  connect(peer);
  expect(api.createMemberInvite.mock.calls).toEqual([[peer], [peer]]);
  expect(root.innerHTML).not.toContain("没有直连路径");
});

it("cancels only the selected connection, retries there and ignores stale clicks after success", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  const update = api.onEngineChanged.mock.calls[0][0];
  update(view);
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  api.cancelMemberPairing.mockResolvedValue({ view, error: null });
  connect(peer);
  api.onEngineEvent.mock.calls[0][0]({
    seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: "p2pnet1:first" } },
  });
  await vi.waitFor(() => expect(root.innerHTML).toContain("p2pnet1:first"));
  click("cancel-add-member");
  await vi.waitFor(() => expect(root.innerHTML).toContain('data-row-action="reprime">连接'));
  expect(api.cancelMemberPairing.mock.calls).toEqual([[peer]]);
  expect(root.innerHTML).not.toContain("取消添加成员");
  connect(peer);
  expect(root.innerHTML).not.toContain("p2pnet1:first");
  api.onEngineEvent.mock.calls[0][0]({ seq: "3", event: { PeerState: { peer, state: "connected" } } });
  update({ ...running(member(peer, "connected")), event_seq: "3" });
  click("row-action", peer);
  expect(root.innerHTML).toContain('data-row-action="disconnect"');
  expect(api.createMemberInvite.mock.calls).toEqual([[peer], [peer]]);
});

it("discards an unusable invitation when the target fails before sending", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  const update = api.onEngineChanged.mock.calls[0][0];
  update(view);
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  connect(peer);
  const deliver = api.onEngineEvent.mock.calls[0][0];
  deliver({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: "p2pnet1:expired" } } });
  await vi.waitFor(() => expect(root.innerHTML).toContain("p2pnet1:expired"));
  deliver({ seq: "3", event: { PeerState: { peer, state: "failed" } } });
  update({ ...running(member(peer, "failed")), event_seq: "3" });
  expect(root.innerHTML).not.toContain("p2pnet1:expired");
  connect(peer);
  expect(api.createMemberInvite.mock.calls).toEqual([[peer], [peer]]);
});

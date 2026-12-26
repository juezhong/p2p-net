import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type EngineView, type PeerRow } from "./model";

const api = vi.hoisted(() => ({
  state: vi.fn(),
  stopNetwork: vi.fn(),
  saveSettings: vi.fn(),
  createMemberInvite: vi.fn(),
  joinMemberInvite: vi.fn(),
  submitMemberReply: vi.fn(),
  cancelMemberPairing: vi.fn(),
  disconnectPeer: vi.fn(),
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
    peers: [{ ip: "10.77.0.1", label: null }, { ip: "10.77.0.3", label: "<PC>" }],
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

function input(field: string, value: string, peer?: string) {
  class Input { dataset = { field, peer }; value = value; }
  vi.stubGlobal("HTMLInputElement", Input);
  const [, handler] = root.addEventListener.mock.calls.find(([name]) => name === "input")!;
  handler({ target: new Input() });
}

function member(ip: string, state: PeerRow["state"] = "idle"): PeerRow {
  return {
    ip, state, label: null, rtt_ms: null, sent_packets: 0, received_packets: 0,
    sent_bytes: 0, received_bytes: 0, drop_total: 0, effective_mtu: 1160,
    last_failure: null, remote_left: null, unpersisted: false,
    actions: ["connected", "reconnecting"].includes(state) ? ["disconnect"]
      : ["pairing", "connecting"].includes(state) ? ["cancel_pairing"] : ["reprime"],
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

function click(action: string, peer?: string, rowAction = "reprime") {
  const [, handler] = root.addEventListener.mock.calls.find(([name]) => name === "click")!;
  handler({ target: { closest: () => ({ dataset: { action, peer, rowAction } }) } });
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
  click("paste-connection");
  paste("exchange", invite);
  expect(root.innerHTML).toContain('data-action="generate-reply"');
  expect(api.joinMemberInvite).not.toHaveBeenCalled();
  click("generate-reply");
  click("generate-reply");
  expect(api.joinMemberInvite.mock.calls).toEqual([[invite]]);
  await Promise.resolve();
  api.onEngineEvent.mock.calls[0][0]({ seq: "2", event: { PairingPrompt: { peer, kind: "reply", text: reply } } });
  await vi.waitFor(() => expect(root.innerHTML).toContain(reply));
  const writeText = vi.fn();
  vi.stubGlobal("navigator", { clipboard: { writeText } });
  click("copy-output");
  expect(writeText).toHaveBeenCalledWith(reply);
  expect(root.innerHTML).toContain('data-field="exchange"');
  expect(root.innerHTML).toContain("稍后继续");
  click("finish-add-member");
  expect(root.innerHTML).not.toContain(reply);
  api.onEngineChanged.mock.calls[0][0]({ ...running(member(peer, "pairing")), event_seq: "3" });
  click("paste-connection");
  expect(root.innerHTML).toContain('data-action="resume-exchange"');
  click("resume-exchange", peer);
  expect(root.innerHTML).toContain(reply);
  expect(api.joinMemberInvite).toHaveBeenCalledTimes(1);
  api.cancelMemberPairing.mockResolvedValue({ view: { ...view, event_seq: "4" }, error: null });
  click("cancel-add-member");
  await vi.waitFor(() => expect(root.innerHTML).toContain("已取消"));
  click("paste-connection");
  expect(root.innerHTML).not.toContain("resume-exchange");
});

it("previews a crossed invite and switches only on one successful acceptance", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  connect(peer);
  const deliver = api.onEngineEvent.mock.calls[0][0];
  const own = envelope(2, "INV");
  deliver({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: own } } });
  await vi.waitFor(() => expect(root.innerHTML).toContain(own));
  await Promise.resolve();
  expect(root.innerHTML).toMatch(/data-field="exchange"[\s\S]*data-action="copy-output"/);
  for (const wrong of [own, envelope(1, "INV")]) {
    paste("exchange", wrong);
    click("generate-reply");
  }
  const incoming = envelope(3, "INV");
  paste("exchange", incoming);
  expect(root.innerHTML).toMatch(/10\.77\.0\.3.*替换.*接受对方邀请/s);
  expect(api.joinMemberInvite).not.toHaveBeenCalled();
  api.joinMemberInvite.mockResolvedValueOnce({ view, error: { code: "invalid", message_zh: "邀请无效" } });
  click("generate-reply");
  await vi.waitFor(() => expect(root.innerHTML).toContain("邀请无效"));
  expect(root.innerHTML).toContain(own);
  api.joinMemberInvite.mockResolvedValue({ view, error: null });
  click("generate-reply");
  click("generate-reply");
  expect(api.joinMemberInvite.mock.calls).toEqual([[incoming], [incoming]]);
  expect(api.cancelMemberPairing).not.toHaveBeenCalled();
  const reply = envelope(2, "REP");
  deliver({ seq: "3", event: { PairingPrompt: { peer, kind: "reply", text: reply } } });
  await vi.waitFor(() => expect(root.innerHTML).toContain(reply));
  deliver({ seq: "4", event: { PairingPrompt: { peer, kind: "invite", text: own } } });
  deliver({ seq: "5", event: { PairingPrompt: { peer, kind: "reply", text: "stale" } } });
  expect(root.innerHTML).toContain(reply);
  expect(root.innerHTML).not.toContain(own);
  const connecting = { ...running(member(peer, "connecting")), event_seq: "6" };
  api.onEngineChanged.mock.calls[0][0](connecting);
  expect(root.innerHTML).toMatch(/双方都接受.*本机提交/);
  expect(root.innerHTML).toContain('data-action="paste-text"');
  for (const invalid of [incoming, reply, envelope(1, "REP")]) {
    paste("exchange", invalid);
    click("generate-reply");
    click("submit-reply");
  }
  expect(api.joinMemberInvite).toHaveBeenCalledTimes(2);
  const answer = envelope(3, "REP");
  paste("exchange", answer);
  expect(root.innerHTML).toContain('data-action="submit-reply"');
  expect(api.submitMemberReply).not.toHaveBeenCalled();
  api.submitMemberReply.mockResolvedValueOnce({ view: connecting, error: { code: "pairing.invalid_text", message_zh: "应答无效" } });
  click("submit-reply");
  await vi.waitFor(() => expect(root.innerHTML).toContain("应答无效"));
  expect(root.innerHTML).toContain(reply);
  api.submitMemberReply.mockResolvedValueOnce({ view: connecting, error: null });
  click("submit-reply");
  click("submit-reply");
  await vi.waitFor(() => expect(root.innerHTML).toContain("应答已提交"));
  expect(api.submitMemberReply.mock.calls).toEqual([[peer, answer], [peer, answer]]);
  expect(root.innerHTML).not.toContain('data-action="submit-reply"');
  deliver({ seq: "7", event: { PeerState: { peer, state: "connected" } } });
  expect(root.innerHTML).toContain("配对成功");
});

it.each([1, 10])("keeps both directions usable after pausing a crossed exchange with .%i", async remote => {
  const peer = `10.77.0.${remote}`;
  const view = running(member(peer));
  const connecting = { ...running(member(peer, "connecting")), event_seq: "3" };
  const deliver = api.onEngineEvent.mock.calls[0][0];
  api.onEngineChanged.mock.calls[0][0](view);
  api.createMemberInvite.mockResolvedValueOnce({ view, error: null });
  connect(peer);
  deliver({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: envelope(2, "INV") } } });
  await Promise.resolve();
  api.joinMemberInvite.mockResolvedValueOnce({ view: connecting, error: null });
  paste("exchange", envelope(remote, "INV"));
  click("generate-reply");
  await Promise.resolve();
  const own = envelope(2, "REP");
  const answer = envelope(remote, "REP");
  paste("exchange", answer);
  deliver({ seq: "3", event: { PairingPrompt: { peer, kind: "reply", text: own } } });
  expect(root.innerHTML).toContain(answer);
  expect(root.innerHTML).toContain(remote === 1 ? `由 ${peer} 提交` : "由本机提交");
  const writeText = vi.fn();
  paste("exchange", "");
  vi.stubGlobal("navigator", { clipboard: { writeText, readText: async () => answer } });
  click("copy-output");
  expect(writeText).toHaveBeenCalledWith(own);
  expect(api.submitMemberReply).not.toHaveBeenCalled();
  click("finish-add-member");
  click("paste-connection");
  if (remote === 1) click("resume-exchange", peer);
  click("paste-text");
  await vi.waitFor(() => expect(root.innerHTML).toContain(answer));
  expect(root.innerHTML).toContain(own);
  expect(api.submitMemberReply).not.toHaveBeenCalled();
  const error = remote === 1 ? { code: "pairing.not_ready", message_zh: "请发送本机应答" } : null;
  api.submitMemberReply.mockResolvedValueOnce({ view: connecting, error });
  click("submit-reply");
  expect(api.submitMemberReply.mock.calls).toEqual([[peer, answer]]);
  if (error) {
    await vi.waitFor(() => expect(root.innerHTML).toContain(error.message_zh));
    expect(root.innerHTML).toContain(own);
    click("copy-output");
    expect(writeText.mock.calls).toEqual([[own], [own]]);
  } else {
    await vi.waitFor(() => expect(root.innerHTML).toContain("应答已提交"));
  }
  expect(api.cancelMemberPairing).not.toHaveBeenCalled();
});

it("ignores a cancelled acceptance and its delayed prompt after retrying the same device", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  const deliver = api.onEngineEvent.mock.calls[0][0];
  let finish!: () => void;
  api.joinMemberInvite.mockReturnValueOnce(new Promise(resolve => {
    finish = () => resolve({ view, error: null });
  }));
  api.cancelMemberPairing.mockResolvedValueOnce({ view: { ...view, event_seq: "2" }, error: null });
  click("paste-connection");
  paste("exchange", envelope(3, "INV"));
  click("generate-reply");
  click("cancel-add-member");
  await vi.waitFor(() => expect(root.innerHTML).toContain("已取消"));
  expect(api.cancelMemberPairing.mock.calls).toEqual([[peer]]);
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  connect(peer);
  deliver({ seq: "3", event: { PairingPrompt: { peer, kind: "invite", text: "fresh" } } });
  finish();
  await Promise.resolve();
  deliver({ seq: "4", event: { PairingPrompt: { peer, kind: "reply", text: "old" } } });
  expect(root.innerHTML).toContain("fresh");
  expect(root.innerHTML).not.toContain(">old<");
});

it("reads only on request and keeps the current exchange on denied or late clipboard reads", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  const incoming = envelope(3, "INV");
  const readText = vi.fn().mockResolvedValueOnce(incoming).mockRejectedValueOnce(Error("denied"));
  vi.stubGlobal("navigator", { clipboard: { readText } });
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  connect(peer);
  const own = envelope(2, "INV");
  api.onEngineEvent.mock.calls[0][0]({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: own } } });
  await Promise.resolve();
  expect(readText).not.toHaveBeenCalled();
  expect(root.innerHTML).toContain('data-action="paste-text"');
  click("paste-text");
  await vi.waitFor(() => expect(root.innerHTML).toContain(incoming));
  click("paste-text");
  await vi.waitFor(() => expect(root.innerHTML).toContain("Ctrl+V"));
  expect(root.innerHTML).toContain(own);
  expect(root.innerHTML).toContain(incoming);
  readText.mockResolvedValueOnce(envelope(1, "INV"));
  click("paste-text");
  paste("exchange", "editing");
  await Promise.resolve();
  expect(root.innerHTML).toContain("editing");
  expect(api.joinMemberInvite).not.toHaveBeenCalled();
});

it("shows saved addresses and escaped names before start without connection actions", () => {
  expect(root.innerHTML).toContain("10.77.0.1");
  expect(root.innerHTML).toContain("10.77.0.3");
  expect(root.innerHTML).toContain("&lt;PC&gt;");
  expect(root.innerHTML).not.toContain('data-action="row-action"');
});

it.each([1, 3])("resumes a morning invite and submits the single-sided reply from .%i that evening", async remote => {
  vi.useFakeTimers({ toFake: ["Date"] });
  try {
    vi.setSystemTime(new Date("2026-12-24T08:00:00"));
    const peer = `10.77.0.${remote}`;
    const view = running(member(peer));
    const update = api.onEngineChanged.mock.calls[0][0];
    update(view);
    api.createMemberInvite.mockResolvedValue({ view, error: null });
    api.submitMemberReply.mockResolvedValue({ view, error: null });
    connect(peer);
    const deliver = api.onEngineEvent.mock.calls[0][0];
    deliver({ seq: "2", event: { PairingPrompt: { peer, kind: "invite", text: envelope(2, "INV") } } });
    await vi.waitFor(() => expect(root.innerHTML).toContain("copy-output"));
    await Promise.resolve();
    paste("exchange", envelope(remote === 1 ? 3 : 1, "REP"));
    click("submit-reply");
    expect(api.submitMemberReply).not.toHaveBeenCalled();
    click("finish-add-member");
    update({ ...running(member(peer, "pairing")), event_seq: "3" });
    vi.setSystemTime(new Date("2026-12-24T15:00:00"));
    const reply = envelope(remote, "REP");
    vi.setSystemTime(new Date("2026-12-24T21:00:00"));
    click("paste-connection");
    paste("exchange", reply);
    expect(root.innerHTML).toContain(envelope(2, "INV"));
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

it("reloads settings and expires only the newest success, never a later error", async () => {
  vi.useFakeTimers();
  const changed = { ...saved, local_display_name: "笔记本", personal_note: "自用" };
  api.saveSettings.mockResolvedValue(changed);
  click("open-edit");
  expect(root.innerHTML).toMatch(/data-field="network-name"[^>]*readonly/);
  input("local-display-name", "笔记本");
  input("personal-note", "自用");
  click("save-edit");
  await vi.advanceTimersByTimeAsync(2000);
  expect(api.saveSettings.mock.calls).toEqual([["home", "笔记本", "自用"]]);
  expect(root.innerHTML).toContain("笔记本");
  expect(root.innerHTML).toContain("网络设置已保存");
  click("open-edit");
  expect(root.innerHTML).toContain('value="自用"');
  click("save-edit");
  await vi.advanceTimersByTimeAsync(1100);
  click("open-edit");
  expect(root.innerHTML).toContain("网络设置已保存");
  api.saveSettings.mockRejectedValueOnce({ code: "config.invalid", category: "config", message_zh: "保存失败" });
  click("save-edit");
  await vi.advanceTimersByTimeAsync(1900);
  api.onEngineChanged.mock.calls[0][0](stoppedEngine());
  expect(root.innerHTML).not.toContain("网络设置已保存");
  expect(root.innerHTML).toContain("保存失败");
  expect(root.innerHTML).toContain('value="自用"');
});

it("saves a private member note locally, cancels edits and isolates other data directories", async () => {
  const storage = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
  api.saveSettings.mockResolvedValue(saved);
  click("open-edit");
  expect(root.innerHTML).toContain('data-field="member-note" data-peer="10.77.0.3"');
  input("member-note", "<书房>", "10.77.0.3");
  click("save-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("start-network"));
  expect(api.saveSettings.mock.calls).toEqual([["home", "工作电脑", ""]]);
  click("open-edit");
  expect(root.innerHTML).toContain('value="&lt;书房&gt;"');
  input("member-note", "未保存", "10.77.0.3");
  click("cancel-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("start-network"));
  api.onEngineChanged.mock.calls[0][0](running(member("10.77.0.3")));
  expect(root.innerHTML).toContain("<strong>&lt;书房&gt;</strong>");
  expect(root.innerHTML).not.toContain("未保存");
  api.state.mockResolvedValue({ ...saved, data_dir: "D:\\other" });
  click("open-edit");
  click("cancel-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("start-network"));
  expect(root.innerHTML).not.toContain("书房");
});

it("keeps saved names and next steps visible when running with zero connections", () => {
  expect(root.innerHTML).toContain("未启动");
  expect(root.innerHTML).not.toContain("删除配置");
  const view = running(member("10.77.0.3"));
  view.status!.overview = "no_members";
  api.onEngineChanged.mock.calls[0][0](view);
  expect(root.innerHTML).toContain("运行中 · 暂无连接");
  expect(root.innerHTML).not.toMatch(/无成员|离线|断开全部/);
  expect(root.innerHTML).toContain("工作电脑");
  expect(root.innerHTML).toContain("&lt;PC&gt;");
  expect(root.innerHTML).toContain('data-row-action="reprime">连接');
  expect(root.innerHTML).toContain('data-action="open-edit"');
  click("open-edit");
  expect(root.innerHTML).toContain("邀请管理");
  expect(root.innerHTML).toContain("停止网络后");
  expect(root.innerHTML).not.toContain('data-action="save-edit"');
});

it("separates device actions from invitation management without exposing the legacy menu", () => {
  expect(root.innerHTML).toContain('data-action="start-network"');
  expect(root.innerHTML).toMatch(/data-action="manage-invites"[^>]*>邀请管理\s*<span>0/);
  api.onEngineChanged.mock.calls[0][0](running(member("10.77.0.3")));
  expect(root.innerHTML).toMatch(/data-action="manage-invites"[^>]*>邀请管理\s*<span>1/);
  expect(root.innerHTML).toMatch(/data-action="invite-device"[^>]*>[^]*?邀请设备<\/button>/);
  expect(root.innerHTML).toMatch(/data-action="paste-connection"[^>]*>[^]*?粘贴连接信息<\/button>/);
  expect(root.innerHTML).toContain('data-action="stop-network"');
  expect(root.innerHTML).not.toMatch(/10\.77\.0\.4|回执|添加成员|data-action="add-member"/);
  click("open-edit");
  click("invitation-manager");
  expect(root.innerHTML).toContain("10.77.0.4");
  expect(root.innerHTML).toContain("已接收 · 选择是否发连接邀请");
  expect(api.createMemberInvite).not.toHaveBeenCalled();
});

it("grades only connected devices with fresh per-link samples and clears on reconnect", () => {
  vi.useFakeTimers();
  const update = api.onEngineChanged.mock.calls[0][0];
  const deliver = api.onEngineEvent.mock.calls[0][0];
  const peers = ["10.77.0.1", "10.77.0.3", "10.77.0.5"].map(ip => member(ip, "connected"));
  const view = running(...peers, member("10.77.0.6"));
  view.status!.overview = "connected";
  peers[0].rtt_ms = 7;
  update(view);
  expect(root.innerHTML.match(/暂无数据/g)).toHaveLength(3);
  let sequence = 1;
  const sample = (peer: string, rtt_ms: number | null) => deliver({ seq: String(++sequence),
    event: { LinkStats: { peer, stats: { generation: 1, rtt_ms } } } });
  sample(peers[0].ip, 12);
  sample(peers[1].ip, 130);
  sample(peers[2].ip, 380);
  sample("10.77.0.6", 45);
  expect(root.innerHTML.match(/data-quality=/g)).toHaveLength(3);
  expect(root.innerHTML).toMatch(/data-quality="good"[^>]*>[^]*?好<\/span>/);
  expect(root.innerHTML).toMatch(/data-quality="fair"[^>]*>[^]*?一般<\/span>/);
  expect(root.innerHTML).toMatch(/data-quality="poor"[^>]*>[^]*?差<\/span>/);
  expect(root.innerHTML).not.toMatch(/380 ms|130 ms|暂无数据/);
  sample(peers[1].ip, null);
  expect(root.innerHTML).not.toContain('data-quality="fair"');
  update({ ...running(member(peers[0].ip, "reconnecting")), event_seq: "7" });
  expect(root.innerHTML).not.toMatch(/data-quality|暂无数据/);
  update({ ...view, event_seq: "8" });
  expect(root.innerHTML.match(/暂无数据/g)).toHaveLength(3);
  sequence = 8;
  sample(peers[0].ip, 20);
  expect(root.innerHTML).toContain('data-quality="good"');
  vi.advanceTimersByTime(3100);
  expect(root.innerHTML.match(/暂无数据/g)).toHaveLength(3);
});

it("rejects samples older than the reconnected snapshot and resets smoothing on generation change", () => {
  vi.useFakeTimers();
  const peer = "10.77.0.3";
  const update = api.onEngineChanged.mock.calls[0][0];
  const deliver = api.onEngineEvent.mock.calls[0][0];
  const sample = (seq: string, generation: number, rtt_ms: number) => deliver({ seq,
    event: { LinkStats: { peer, stats: { generation, rtt_ms } } } });
  update(running(member(peer, "connected")));
  sample("2", 1, 18);
  update({ ...running(member(peer, "reconnecting")), event_seq: "5" });
  update({ ...running(member(peer, "connected")), event_seq: "6" });
  sample("3", 1, 320);
  expect(root.innerHTML).toContain("暂无数据");
  sample("7", 2, 30);
  sample("8", 2, 110);
  expect(root.innerHTML).toContain('data-quality="good"');
  sample("9", 3, 220);
  expect(root.innerHTML).toContain('data-quality="poor"');
  sample("10", 3, -20);
  expect(root.innerHTML).toContain("暂无数据");
});

it("lets another member connect while cancellation is pending without losing its prompt", async () => {
  const first = "10.77.0.1", other = "10.77.0.3";
  const view = running(member(first, "pairing"), member(other));
  api.onEngineChanged.mock.calls[0][0](view);
  let finish!: () => void;
  api.cancelMemberPairing.mockReturnValueOnce(new Promise(resolve => {
    finish = () => resolve({ view: running(member(first), member(other, "pairing")), error: null });
  }));
  api.createMemberInvite.mockResolvedValue({ view, error: null });
  expect(root.innerHTML).toContain('data-row-action="cancel_pairing">取消');
  click("row-action", first, "cancel_pairing");
  click("row-action", first, "cancel_pairing");
  expect(api.cancelMemberPairing.mock.calls).toEqual([[first]]);
  connect(other);
  expect(api.createMemberInvite.mock.calls).toEqual([[other]]);
  api.onEngineEvent.mock.calls[0][0]({ seq: "2", event: {
    PairingPrompt: { peer: other, kind: "invite", text: "p2pnet1:other" },
  } });
  finish();
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(root.innerHTML).toContain("p2pnet1:other");
});

it("keeps failures beside their retry action and distinguishes engine loss", () => {
  const failed = member("10.77.0.3", "failed");
  failed.last_failure = { category: "transport", code: "transport.no_direct_path", message_zh: "无法直连" };
  const view = running(member("10.77.0.1", "connected"), failed);
  view.status!.overview = "partial_reconnect";
  const update = api.onEngineChanged.mock.calls[0][0];
  update(view);
  expect(root.innerHTML).toContain("已连接 1/2");
  expect(root.innerHTML).toContain("部分成员连接失败");
  expect(root.innerHTML).toMatch(/data-peer-row="10.77.0.3"[\s\S]*直连/);
  expect(root.innerHTML).toContain('data-row-action="reprime">重试');
  expect(root.innerHTML).not.toContain("banner error");
  update({ ...view, phase: "engine_error", engine_pid: 987654, exit_code: 13579,
    message: { code: "engine.lost", category: "engine", message_zh: "引擎失联", detail: "D:\\private" } });
  expect(root.innerHTML).toContain("引擎失联");
  expect(root.innerHTML).toContain("恢复引擎");
  expect(root.innerHTML).not.toMatch(/private|987654|13579|engine\.lost|row-action/);
});

it.each(["connected", "reconnecting"] as const)("ends only the selected %s session after confirmation", async state => {
  const target = "10.77.0.3", other = "10.77.0.1";
  const view = running(member(other, state), member(target, state));
  view.status!.overview = state;
  const label = state === "connected" ? "断开" : "停止重连";
  api.onEngineChanged.mock.calls[0][0](view);
  if (state === "reconnecting") expect(root.innerHTML).toContain("全部成员重连中");
  expect(root.innerHTML).toContain(`data-row-action="disconnect">${label}</button>`);
  click("row-action", target, "disconnect");
  expect(root.innerHTML).toContain(`${label} ${target}？`);
  expect(api.disconnectPeer).not.toHaveBeenCalled();
  api.disconnectPeer.mockResolvedValue({ view: running(member(other, state), member(target)), error: null });
  click("disconnect-peer-confirm");
  await vi.waitFor(() => expect(root.innerHTML).toContain(`data-peer="${target}" data-row-action="reprime"`));
  expect(root.innerHTML).toContain(`data-peer="${other}" data-row-action="disconnect"`);
  expect(api.disconnectPeer.mock.calls).toEqual([[target]]);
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
  expect(root.innerHTML).toContain('data-field="exchange"');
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

it("offers recovery when the invitation response itself reports engine failure", async () => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  api.createMemberInvite.mockResolvedValueOnce({
    view: { ...view, phase: "engine_error", status: null },
    error: { code: "engine.lost", category: "engine", message_zh: "引擎失联" },
  });
  connect(peer);
  await vi.waitFor(() => expect(root.innerHTML).toContain('data-action="start-network"'));
  expect(root.innerHTML).not.toContain("正在生成连接邀请");
});

it.each(["cancel", "stop"])("allows %s before invite returns and ignores the late failure", async action => {
  const peer = "10.77.0.3";
  const view = running(member(peer));
  api.onEngineChanged.mock.calls[0][0](view);
  let rejectInvite!: (error: Error) => void;
  api.createMemberInvite.mockReturnValueOnce(new Promise((_, reject) => { rejectInvite = reject; }));
  connect(peer);
  if (action === "cancel") {
    api.cancelMemberPairing.mockResolvedValueOnce({ view, error: null });
    expect(root.innerHTML).toMatch(/data-action="cancel-add-member"\s*>/);
    click("cancel-add-member");
    await vi.waitFor(() => expect(root.innerHTML).toContain('data-row-action="reprime">连接'));
    expect(api.cancelMemberPairing.mock.calls).toEqual([[peer]]);
  } else {
    api.stopNetwork.mockResolvedValueOnce(stoppedEngine());
    expect(root.innerHTML).toMatch(/data-action="stop-network"\s*>/);
    click("stop-network");
    click("stop-confirm-yes");
    await vi.waitFor(() => expect(root.innerHTML).toContain('data-action="start-network"'));
  }
  rejectInvite(new Error("过期邀请失败"));
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(root.innerHTML).toContain(peer);
  expect(root.innerHTML).not.toContain("过期邀请失败");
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
  vi.useFakeTimers();
  api.onEngineEvent.mock.calls[0][0]({ seq: "3", event: { PeerState: { peer, state: "connected" } } });
  expect(root.innerHTML).toContain("配对成功");
  vi.advanceTimersByTime(3000);
  update({ ...running(member(peer, "connected")), event_seq: "3" });
  expect(root.innerHTML).not.toContain("配对成功");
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

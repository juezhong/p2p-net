import { describe, expect, it } from "vitest";

import {
  applyEngineEvent,
  applyEngineView,
  awaitCredential,
  awaitInvite,
  cancelAddMember,
  chooseAddMemberMethod,
  clearInviteAutoCopy,
  connectionInviteIssue,
  continueAddMember,
  credentialSent,
  enterConnectionInvite,
  finishAddMember,
  hydrate,
  inviteSent,
  enterReply,
  interruptionResult,
  checkResult,
  markOneTimeLost,
  openManualPairing,
  overviewText,
  peerAddressIssue,
  peerStateLabel,
  primaryAction,
  receiptIssue,
  processReceipt,
  prepareRevocations,
  confirmRevocations,
  invitationManager,
  receiptStepForAddMember,
  setReceiptInput,
  recoverAfterReload,
  memberFailure,
  peerRows,
  replySent,
  reservationCandidates,
  reservationPreview,
  secondaryActions,
  selectNewReservation,
  selectReservation,
  setDisconnectAllConfirm,
  setDisconnectConfirmPeer,
  setError,
  startAddMember,
  stoppedEngine,
  wizardDirty,
  type AppSnapshot,
  type EngineStatusSummary,
  type EngineView,
  type PeerRow,
  type ReservationRow,
} from "./model";

const stoppedSnapshot: AppSnapshot = {
  phase: "configured",
  data_dir: "D:\\p2p data",
  default_data_dir: "C:\\app\\data",
  data_dir_error: null,
  config: {
    network_name: "home",
    virtual_ip: "10.77.0.1",
    role: "creator",
    peer_count: 0,
    mtu: 1160,
    tun_name: "p2pnet0",
    peers: [],
  },
  config_error: null,
  local_display_name: "Alice",
  version: "0.2.0",
  log_dir: "C:\\app\\logs",
  engine: stoppedEngine(),
  offline_reservations: [],
  reservations_error: null,
};

function engine(overrides: Partial<EngineView> = {}): EngineView {
  return { ...stoppedEngine(), ...overrides };
}

function peerRow(overrides: Partial<PeerRow> = {}): PeerRow {
  return {
    ip: "10.77.0.2",
    label: null,
    state: "connected",
    rtt_ms: 7,
    sent_packets: 10,
    received_packets: 9,
    sent_bytes: 1000,
    received_bytes: 900,
    drop_total: 2,
    effective_mtu: 1160,
    last_failure: null,
    remote_left: null,
    unpersisted: false,
    actions: ["disconnect"],
    ...overrides,
  };
}

function reservationRow(overrides: Partial<ReservationRow> = {}): ReservationRow {
  return {
    epoch: "7",
    assigned: "10.77.0.2",
    inviter: "10.77.0.1",
    state: "acknowledged",
    session: "idle",
    owner: true,
    persisted: true,
    pending_broadcast: false,
    ...overrides,
  };
}

function runningSnapshot(
  peers: PeerRow[] = [],
  reservations: ReservationRow[] = [],
): AppSnapshot {
  const status: EngineStatusSummary = {
    engine_state: "running",
    peer_total: peers.length,
    peer_connected: peers.filter((row) => row.state === "connected").length,
    unpersisted_peers: peers.filter((row) => row.unpersisted).length,
    drop_unknown_address: 0,
    drop_peer_offline: 0,
    drop_invalid: 0,
    peers,
    reservations,
    overview:
      peers.some((row) => row.state === "connected")
        ? "connected"
        : peers.length === 0
          ? "no_members"
          : "connecting",
  };
  return {
    ...stoppedSnapshot,
    engine: engine({
      phase: "running",
      engine_version: "0.2.0",
      instance_id: "a".repeat(32),
      event_seq: "1",
      status,
    }),
  };
}

function inviteStepModel(reservations: ReservationRow[] = [reservationRow()]) {
  let model = startAddMember(hydrate(runningSnapshot([], reservations)));
  model = chooseAddMemberMethod(model, "invite");
  return continueAddMember(model);
}

describe("engine recovery", () => {
  it("explains a direct-path rejection even before a failure snapshot arrives", () => {
    const attempt = openManualPairing(hydrate(runningSnapshot()), "10.77.0.2");
    const rejected = setError(attempt, {
      code: "transport.no_direct_path", category: "transport", message_zh: "无法建立直连路径", detail: null,
    });
    expect(rejected.error?.message_zh).toMatch(/10\.77\.0\.2.*直连.*保留.*原地址重试/);
    expect(setError(finishAddMember(rejected), rejected.error).error).toEqual(rejected.error);
  });

  it("keeps a stop unconfirmed until a fresh check and offers another stop if still running", () => {
    const current = runningSnapshot();
    const pending = interruptionResult(hydrate(current), current.engine, null, current.engine);
    expect(pending.error?.check).toEqual({ peer: null });
    const checked = checkResult(pending, current.engine, pending.error?.check);
    expect(checked.notice).toContain("仍在运行");
    expect(secondaryActions(checked)).toContainEqual(expect.objectContaining({ id: "stop-network", enabled: true }));
    expect(applyEngineView(pending, stoppedEngine()).error).toBeNull();
  });

  it("keeps stop in progress when a cancellation arrives, and leaves a confirmed idle wait", () => {
    const peer = peerRow({ state: "pairing", actions: ["cancel_pairing"] });
    const current = runningSnapshot([peer], [reservationRow()]);
    const waiting = inviteSent(openManualPairing(hydrate(current), peer.ip));
    const idle = runningSnapshot([peerRow({ state: "idle", actions: ["reprime"] })], [reservationRow()]);
    const stopping = applyEngineView(hydrate(current), { ...current.engine, phase: "stopping" });
    expect(interruptionResult(stopping, current.engine, peer.ip, idle.engine)).toBe(stopping);
    const checked = checkResult(waiting, idle.engine, { peer: peer.ip });
    expect(checked.screen.kind).toBe("running");
    expect(checked.notice).toContain("未连接");
    expect(checked.snapshot?.engine.status?.reservations).toEqual([reservationRow()]);
  });

  it("ignores results of stop, cancel and status checks from before recovery", () => {
    const previous = runningSnapshot([peerRow({ state: "failed" })]).engine;
    const pending = interruptionResult(hydrate(runningSnapshot()), previous, null, null);
    expect(pending.error?.message_zh).toContain("停止网络结果未确认");
    const recovered = applyEngineView(pending, { ...runningSnapshot().engine, instance_id: "b".repeat(32) });
    expect(interruptionResult(recovered, previous, null, stoppedEngine())).toBe(recovered);
    expect(interruptionResult(recovered, previous, "10.77.0.2", previous)).toBe(recovered);
    expect(checkResult(recovered, previous, pending.error?.check)).toBe(recovered);
    expect(recovered.error).toBeNull();
  });

  it("checks an unconfirmed cancellation against live status instead of claiming success", () => {
    const peer = peerRow({ state: "connecting", actions: ["cancel_pairing"] });
    const current = runningSnapshot([peer], [reservationRow()]);
    const pending = interruptionResult(hydrate(current), current.engine, peer.ip, null);
    expect(pending.notice).toBeNull();
    expect(pending.error?.message_zh).toMatch(/10\.77\.0\.2.*取消.*未确认/);
    expect(pending.error?.check).toEqual({ peer: peer.ip });
    const connected = runningSnapshot([peerRow()], [reservationRow()]);
    const checked = checkResult(pending, connected.engine, pending.error!.check!);
    expect(checked.error).toBeNull();
    expect(checked.notice).toMatch(/10\.77\.0\.2.*已连接.*断开/);
    expect(checked.snapshot?.engine.status?.reservations).toEqual([reservationRow()]);
  });

  it("offers original-address retry only for a failed direct path, not a waiting peer", () => {
    const failed = peerRow({ state: "failed", actions: ["reprime"], last_failure: {
      code: "transport.no_direct_path", category: "transport", message_zh: "无法建立直连路径", detail: null,
    } });
    const waiting = peerRow({ ip: "10.77.0.3", state: "pairing", actions: ["cancel_pairing"] });
    const current = runningSnapshot([failed, waiting], [reservationRow()]);
    const model = hydrate(current);
    expect(peerRows(model).map(memberFailure).filter(Boolean)).toEqual([
      expect.stringMatching(/10\.77\.0\.2.*直连.*保留.*原地址重试/),
    ]);
    const attempt = applyEngineView(model, runningSnapshot([peerRow(), waiting], [reservationRow()]).engine);
    expect(attempt.snapshot?.engine.status?.reservations).toEqual([reservationRow()]);
    expect(peerRows(attempt).map(memberFailure).filter(Boolean)).toEqual([]);
  });

  it("keeps the network running with zero connections while a peer has not replied", () => {
    const waiting = peerRow({ state: "pairing", actions: ["cancel_pairing"] });
    const current = runningSnapshot([waiting], [reservationRow()]);
    expect(overviewText(current.engine.status!)).toMatch(/运行中.*等待.*回应/);
    expect(overviewText({ ...current.engine.status!, overview: "members_failed" })).not.toContain("离线");
    expect(hydrate(current).error).toBeNull();
    expect(overviewText(runningSnapshot().engine.status!)).toContain("运行中");
  });

  it("keeps a mismatched reply editable for the target without leaking pasted details", () => {
    const waiting = inviteSent(awaitInvite(startAddMember(hydrate(runningSnapshot())), "10.77.0.2"));
    const rejected = setError(waiting, {
      code: "pairing.peer_mismatch", category: "pairing", message_zh: "配对地址不匹配", detail: "private input",
    });
    expect(rejected.error?.message_zh).toMatch(/10\.77\.0\.2.*不匹配.*保留.*重新粘贴/);
    expect(rejected.error?.detail).toBeNull();
    expect(primaryAction(rejected).id).toBe("submit-reply");
    expect(secondaryActions(rejected).some(action => action.id === "finish-add-member")).toBe(true);
  });

  it("leaves a pending operation on engine loss and checks for exit before restart", () => {
    const current = runningSnapshot([], [reservationRow()]);
    const pending = awaitInvite(startAddMember(hydrate(current)), "10.77.0.2");
    const lost = applyEngineView({ ...pending, busy: true }, {
      ...current.engine, phase: "engine_error", engine_pid: 42,
      message: { code: "ipc.pipe", category: "ipc", message_zh: "引擎失联", detail: null },
    });
    expect(lost.screen.kind).toBe("engine-error");
    expect(lost.busy).toBe(false);
    expect(lost.snapshot?.config).toEqual(current.config);
    expect(secondaryActions(lost)).toContainEqual(expect.objectContaining({ id: "check-engine", enabled: true }));
    expect(secondaryActions(lost).some(action => action.id === "start-network" && action.enabled)).toBe(false);
  });
});

describe("add-member entry choice", () => {
  it("requires an explicit invite/paste choice with no default", () => {
    const model = startAddMember(hydrate(runningSnapshot()));
    expect(model.screen).toEqual({ kind: "add-member", step: "method" });
    expect(model.addMemberMethod).toBe(null);
    expect(primaryAction(model).enabled).toBe(false);
    expect(primaryAction(model).reason).toContain("没有默认选项");

    const invite = chooseAddMemberMethod(model, "invite");
    expect(primaryAction(invite).enabled).toBe(true);
    expect(continueAddMember(invite).screen).toEqual({
      kind: "add-member",
      step: "reserve",
    });

    const paste = chooseAddMemberMethod(model, "paste_invite");
    expect(continueAddMember(paste).screen).toEqual({
      kind: "add-member",
      step: "paste-invite",
    });
  });

  it("offers manual pairing only as an escape hatch", () => {
    const model = openManualPairing(hydrate(runningSnapshot()), "10.77.0.3");
    expect(model.screen).toEqual({ kind: "add-member", step: "manual" });
    expect(model.manualPeer).toBe("10.77.0.3");
    expect(primaryAction(model).id).toBe("create-manual-invite");
    expect(secondaryActions(model).map((action) => action.id)).toEqual([
      "back-to-method",
      "cancel-add-member",
    ]);
  });
});

describe("explicit reservation selection", () => {
  it("previews the lowest eligible address without turning automatic selection into a manual request", () => {
    const config = { ...stoppedSnapshot.config!, virtual_ip: "10.77.0.5" };
    const initial = selectNewReservation(invitationManager(hydrate({ ...stoppedSnapshot, config })));
    expect(reservationPreview(initial)).toBe("10.77.0.1");
    expect(initial.requestedIp).toBe("");
    const running = runningSnapshot([peerRow({ state: "closed" }), peerRow({ ip: "10.77.0.254" })], [
      reservationRow({ assigned: "10.77.0.3", state: "released", persisted: false }),
      reservationRow({ assigned: "10.77.0.4", owner: false }),
      reservationRow({ assigned: "10.77.0.6", state: "released", pending_broadcast: true }),
      reservationRow({ assigned: "10.77.0.7", state: "released" }),
    ]);
    const model = selectNewReservation(invitationManager(hydrate({ ...running, config })));
    expect(reservationPreview(model)).toBe("10.77.0.7");
    for (const requestedIp of ["10.77.0.1", "10.77.0.3"]) {
      expect(primaryAction({ ...model, requestedIp }).enabled).toBe(false);
    }
  });

  it("confirms only local targets and keeps failed and remote rows on partial revocation", async () => {
    const first = reservationRow();
    const second = reservationRow({ assigned: "10.77.0.3" });
    const remote = reservationRow({ assigned: "10.77.0.4", owner: false });
    let model = prepareRevocations(inviteStepModel([first, second, remote]), [first.assigned, second.assigned, remote.assigned]);
    expect(model.revocations).toEqual([first, second]);
    expect(reservationCandidates(model)).toEqual([first, second]);
    await confirmRevocations(() => model, next => { model = next; }, async peer => {
      if (peer === second.assigned) throw Error("timeout");
      return { view: runningSnapshot([], [second, remote]).engine, error: null };
    });
    expect(model.snapshot?.engine.status?.reservations).toEqual([second, remote]);
    expect(model.revocationResults).toEqual(["10.77.0.2：本机已撤销", "10.77.0.3：结果未明，请刷新核对"]);
  });

  it("allows automatic or available specific IPs and protects members and remote reservations", () => {
    const model = selectNewReservation(invitationManager(hydrate(runningSnapshot([peerRow()], [
      reservationRow({ assigned: "10.77.0.4", owner: false }),
    ]))));
    expect(primaryAction(model).enabled).toBe(true);
    for (const requestedIp of ["10.77.0.1", "10.77.0.2", "10.77.0.4", "10.77.0.255"]) {
      expect(primaryAction({ ...model, requestedIp }).enabled).toBe(false);
    }
    expect(primaryAction({ ...model, requestedIp: "10.77.0.5" }).enabled).toBe(true);
  });

  it("reconciles a lost acceptance reply before retrying the preserved review", async () => {
    const row = reservationRow({ state: "offered" });
    let model = receiptStepForAddMember(selectReservation(inviteStepModel([row]), row.assigned));
    model.receiptInput = "p2pack1:AAAA";
    let submissions = 0;
    const act = () => processReceipt(() => model, next => { model = next; }, {
      reviewMemberReceipt: async () => submissions ? "acknowledged" : "offered",
      ackMemberReceipt: async () => { submissions++; throw Error("pipe closed"); },
    });
    await expect(act()).rejects.toThrow();
    expect(model.receiptInput).toBe("p2pack1:AAAA");
    await act();
    expect(primaryAction(model).id).toBe("create-connection-invite");
    expect(submissions).toBe(1);
  });

  it("accepts once on explicit confirmation and waits for a separate connection choice", async () => {
    const row = reservationRow({ state: "offered" });
    let model = receiptStepForAddMember(selectReservation(inviteStepModel([row]), row.assigned));
    model.receiptInput = "p2pack1:AAAA";
    const submitted: string[] = [];
    const act = () => processReceipt(() => model, next => { model = next; }, {
      reviewMemberReceipt: async () => "offered",
      ackMemberReceipt: async (text, assigned) => {
        submitted.push(`${assigned}:${text}`);
        return { view: runningSnapshot([], [reservationRow()]).engine, error: null,
          offline: false, retryable: false, snapshot: null, assigned: null, credential: null };
      },
    });
    expect(submitted).toEqual([]);
    await Promise.all([act(), act()]);
    for (const leave of [invitationManager, finishAddMember]) {
      model = applyEngineEvent(model, { seq: "5", event: { PairingPrompt: {
        kind: "invite", peer: row.assigned, text: "p2pnet1:OLD",
      } } });
      expect(primaryAction(model).id).toBe("create-connection-invite");
      expect(model.oneTimeInvite).toBeNull();
      model = selectReservation(invitationManager(leave(model)), row.assigned);
      await act();
    }
    expect(submitted).toEqual(["10.77.0.2:p2pack1:AAAA"]);
  });

  it("keeps the reviewed receipt on back and later without accepting or cancelling", async () => {
    const row = reservationRow({ state: "offered" });
    let model = receiptStepForAddMember(selectReservation(inviteStepModel([row]), row.assigned));
    model = setReceiptInput(model, "p2pack1:AAAA");
    expect(primaryAction(model).id).toBe("review-receipt");
    for (const leave of [invitationManager, finishAddMember]) {
      expect(secondaryActions(model).map(action => action.id)).toEqual(["invitation-manager", "finish-add-member"]);
      model = selectReservation(invitationManager(leave(model)), row.assigned);
      expect(primaryAction(model).id).toBe("review-receipt");
      expect(model.receiptInput).toBe("p2pack1:AAAA");
      expect(reservationCandidates(model)).toEqual([row]);
    }
  });

  it("requires a click even when there is exactly one reservation", () => {
    let model = inviteStepModel();
    expect(model.screen).toEqual({ kind: "add-member", step: "reserve" });
    const disabled = primaryAction(model);
    expect(disabled.enabled).toBe(false);
    expect(disabled.reason).toContain("只有一条也要点选");

    model = selectReservation(model, "10.77.0.2");
    expect(primaryAction(model).id).toBe("create-connection-invite");
    expect(primaryAction(model).enabled).toBe(true);
  });

  it("offered reservations go to the receipt step and new ones allocate", () => {
    let offered = inviteStepModel([reservationRow({ state: "offered" })]);
    offered = selectReservation(offered, "10.77.0.2");
    expect(primaryAction(offered).id).toBe("paste-receipt");
    expect(receiptStepForAddMember(offered).screen).toEqual({
      kind: "add-member",
      step: "await-receipt",
    });

    const fresh = selectNewReservation(inviteStepModel([]));
    expect(primaryAction(fresh).id).toBe("reserve-new");
  });

  it("ignores a selection that is remote, released or missing", () => {
    const model = inviteStepModel([
      reservationRow({ assigned: "10.77.0.4", owner: false }),
      reservationRow({ assigned: "10.77.0.5", state: "released" }),
    ]);
    expect(selectReservation(model, "10.77.0.4")).toBe(model);
    expect(selectReservation(model, "10.77.0.5")).toBe(model);
    expect(selectReservation(model, "10.77.0.9")).toBe(model);
    expect(model.reservationSelection).toBe(null);
  });
});

describe("inviter and joiner one-time texts", () => {
  it("ends the wait only on the selected member's connection failure", () => {
    const waiting = replySent(openManualPairing(hydrate(runningSnapshot()), "10.77.0.3"));
    const failed = (peer: string) => ({ PeerState: { peer, state: "failed" } });
    const other = applyEngineEvent(waiting, { seq: "2", event: failed("10.77.0.2") });
    expect(other.screen).toEqual({ kind: "add-member", step: "await-confirmation" });
    const result = applyEngineEvent(other, { seq: "3", event: failed("10.77.0.3") });
    expect(result.screen.kind).toBe("running");
    expect(result.notice).not.toContain("成功");
  });

  it("does not replace a successful retry with a late failed snapshot", () => {
    const connected = runningSnapshot([peerRow()]);
    connected.engine.event_seq = "10";
    const failed = runningSnapshot([peerRow({ state: "failed", actions: ["reprime"] })]);
    failed.engine.event_seq = "9";
    const result = applyEngineView(hydrate(connected), failed.engine);
    expect(result.snapshot?.engine.status?.peers[0].actions).toEqual(["disconnect"]);
  });

  it("can leave B waiting and start C without cancelling B", () => {
    const waiting = peerRow({ state: "pairing", actions: ["cancel_pairing"] });
    const snapshot = runningSnapshot([waiting, peerRow({ ip: "10.77.0.3", state: "idle", actions: ["reprime"] })]);
    const model = inviteSent(openManualPairing(hydrate(snapshot), waiting.ip));
    for (const step of [model, replySent(model)]) {
      expect(secondaryActions(step)).toContainEqual(
        expect.objectContaining({ id: "finish-add-member", enabled: true }),
      );
      const other = openManualPairing(finishAddMember(step), "10.77.0.3");
      expect(primaryAction(other).enabled).toBe(true);
      expect(other.snapshot?.engine.status?.peers[0].actions).toEqual(["cancel_pairing"]);
    }
  });

  it("ignores old success after cancellation and across an engine restart", () => {
    const peer = "10.77.0.2";
    let model = awaitInvite(openManualPairing(hydrate(runningSnapshot()), peer));
    model = applyEngineEvent(model, { seq: "9", event: { PeerState: { peer, state: "idle" } } });
    model = awaitInvite(openManualPairing(cancelAddMember(model), peer));
    const connected = { PeerState: { peer, state: "connected" } };
    model = applyEngineEvent(model, { seq: "8", event: connected });
    expect(model.screen.kind).toBe("add-member");
    model = applyEngineView(model, { ...runningSnapshot().engine, instance_id: "b".repeat(32) });
    model = awaitInvite(openManualPairing(model, peer));
    const late = { instance_id: "a".repeat(32), seq: "10", event: connected };
    model = applyEngineEvent(model, late);
    expect(model.screen.kind).toBe("add-member");
    expect(model.snapshot?.engine.event_seq).toBe("1");
    const current = { instance_id: "b".repeat(32), seq: "2", event: connected };
    expect(applyEngineEvent(model, current).screen.kind).toBe("running");
  });

  it("keeps C's invitation when B sends a prompt or fails", () => {
    let model = awaitInvite(openManualPairing(hydrate(runningSnapshot()), "10.77.0.3"));
    model = applyEngineEvent(model, {
      seq: "2",
      event: { PairingPrompt: { kind: "invite", peer: "10.77.0.3", text: "p2pnet1:C" } },
    });
    model = applyEngineEvent(model, {
      seq: "3",
      event: { PairingPrompt: { kind: "reply", peer: "10.77.0.2", text: "p2pnet1:B" } },
    });
    model = applyEngineEvent(model, {
      seq: "4",
      event: { PeerState: { peer: "10.77.0.2", state: "failed" } },
    });
    expect(model.screen).toEqual({ kind: "add-member", step: "invite" });
    expect(model.oneTimeInvite).toBe("p2pnet1:C");
    expect(model.pairingPeer).toBe("10.77.0.3");
  });

  it("shows the join credential, INVITE and REPLY exactly once via events", () => {
    let model = inviteStepModel();
    model = selectNewReservation(model);
    model = awaitCredential(model);
    model = applyEngineEvent(model, {
      seq: "2",
      event: {
        JoinCredential: {
          inviter: "10.77.0.1",
          assigned: "10.77.0.2",
          credential: "p2pjoin1:ONCE",
        },
      },
    });
    expect(model.screen).toEqual({
      kind: "add-member",
      step: "join-credential",
    });
    expect(model.oneTimeJoinCredential).toBe("p2pjoin1:ONCE");
    expect(model.pairingPeer).toBe("10.77.0.2");

    model = credentialSent(model);
    expect(model.screen).toEqual({ kind: "add-member", step: "await-receipt" });
    expect(receiptIssue("p2pack1:AAAA")).toBe(null);
    expect(primaryAction({ ...model, receiptInput: "p2pack1:AAAA" }).enabled).toBe(
      true,
    );

    model = awaitInvite(model);
    model = applyEngineEvent(model, {
      seq: "3",
      event: {
        PairingPrompt: { kind: "invite", peer: "10.77.0.2", text: "p2pnet1:INV" },
      },
    });
    expect(model.screen).toEqual({ kind: "add-member", step: "invite" });
    expect(model.oneTimeInvite).toBe("p2pnet1:INV");

    model = inviteSent(model);
    model = applyEngineEvent(model, {
      seq: "4",
      event: {
        PairingPrompt: { kind: "reply", peer: "10.77.0.2", text: "p2pnet1:REP" },
      },
    });
    expect(model.screen).toEqual({ kind: "add-member", step: "await-reply" });
    expect(model.oneTimeReply).toBeNull();
    expect(replySent(model).screen).toEqual({
      kind: "add-member",
      step: "await-confirmation",
    });
  });

  it("ignores the comparison code and never shows a six-digit prompt", () => {
    let model = inviteStepModel();
    model = applyEngineEvent(model, {
      seq: "2",
      event: {
        PairingPrompt: {
          kind: "comparison_code",
          peer: "10.77.0.2",
          code: "123456",
        },
      },
    });
    expect(JSON.stringify(model)).not.toContain("123456");
    expect(model.screen).toEqual({ kind: "add-member", step: "reserve" });
  });

  it("ignores unsolicited replies before accepting an invite", () => {
    let model = startAddMember(hydrate(runningSnapshot()));
    model = chooseAddMemberMethod(model, "paste_invite");
    model = continueAddMember(model);
    expect(model.screen).toEqual({ kind: "add-member", step: "paste-invite" });
    expect(primaryAction({ ...model, connectionInput: "p2pnet1:INV" }).id).toBe(
      "generate-reply",
    );
    model = applyEngineEvent(model, {
      seq: "2",
      event: {
        PairingPrompt: { kind: "reply", peer: "10.77.0.1", text: "p2pnet1:REP" },
      },
    });
    expect(model.screen).toEqual({ kind: "add-member", step: "paste-invite" });
    expect(model.pairingPeer).toBeNull();
  });

  it("a connected peer leaves the wizard for the running console", () => {
    let model = awaitInvite(inviteStepModel(), "10.77.0.2");
    model = applyEngineEvent(model, {
      seq: "2",
      event: {
        PairingPrompt: { kind: "invite", peer: "10.77.0.2", text: "p2pnet1:INV" },
      },
    });
    expect(model.screen.kind).toBe("add-member");
    model = applyEngineEvent(model, {
      seq: "3",
      event: { PeerState: { peer: "10.77.0.2", state: "connected" } },
    });
    expect(model.screen.kind).toBe("running");
    expect(model.notice).toContain("配对成功");
    expect(model.oneTimeInvite).toBe(null);
  });
});

describe("one-time text loss is reported honestly", () => {
  it("offers the correct regeneration action for a lost connection INVITE", () => {
    let model = awaitInvite(inviteStepModel(), "10.77.0.2");
    model = applyEngineEvent(model, {
      seq: "2",
      event: {
        PairingPrompt: { kind: "invite", peer: "10.77.0.2", text: "p2pnet1:INV" },
      },
    });
    model = markOneTimeLost(model, "事件流出现缺口");
    expect(model.screen).toEqual({ kind: "add-member", step: "lost" });
    expect(model.oneTimeInvite).toBe(null);
    expect(model.lostReason).toContain("缺口");
    expect(model.lostRecovery).toBe("regenerate_invite");
    expect(primaryAction(model).id).toBe("regenerate-invite");
    expect(primaryAction(model).enabled).toBe(true);
    expect(secondaryActions(model).map((action) => action.id)).toEqual([
      "finish-add-member",
      "cancel-add-member",
    ]);
  });

  it("asks the inviter to cancel the reservation when the credential is lost", () => {
    let model = inviteStepModel();
    model = awaitCredential(model);
    model = markOneTimeLost(model, "引擎实例已变化");
    expect(model.screen).toEqual({ kind: "add-member", step: "lost" });
    expect(model.lostRecovery).toBe("cancel_reservation_reinvite");
    expect(primaryAction(model).id).toBe("cancel-reservation-reinvite");
    expect(primaryAction(model).enabled).toBe(true);

    const stopped = hydrate(stoppedSnapshot);
    const lostStopped = markOneTimeLost(
      { ...stopped, pairingPeer: "10.77.0.2" },
      "WebView 重建",
      "cancel_reservation_reinvite",
      true,
    );
    expect(primaryAction(lostStopped).enabled).toBe(false);
    expect(primaryAction(lostStopped).reason).toContain("引擎");
  });

  it("offers re-paste actions for the joiner and the receipt", () => {
    let joiner = startAddMember(hydrate(runningSnapshot()));
    joiner = chooseAddMemberMethod(joiner, "paste_invite");
    joiner = continueAddMember(joiner);
    joiner = enterReply(joiner, "10.77.0.1", "p2pnet1:REP");
    joiner = markOneTimeLost(joiner, "WebView 重建");
    expect(joiner.lostRecovery).toBe("re_paste_invite");
    expect(primaryAction(joiner).id).toBe("re-paste-invite");

    let inviter = inviteStepModel([reservationRow({ state: "offered" })]);
    inviter = selectReservation(inviter, "10.77.0.2");
    inviter = receiptStepForAddMember(inviter);
    inviter = markOneTimeLost(inviter, "事件缺口");
    expect(inviter.lostRecovery).toBe("re_paste_receipt");
    expect(primaryAction(inviter).id).toBe("re-paste-receipt");
  });

  it("a fresh snapshot never restores one-time text", () => {
    const model = hydrate(runningSnapshot([peerRow()]));
    expect(model.oneTimeJoinCredential).toBe(null);
    expect(model.oneTimeInvite).toBe(null);
    expect(model.oneTimeReply).toBe(null);
  });
});

describe("peer rows and global overview", () => {
  it("labels every sub-state", () => {
    expect(peerStateLabel("idle")).toBe("未连接");
    expect(peerStateLabel("pairing")).toBe("配对中");
    expect(peerStateLabel("connecting")).toBe("连接中");
    expect(peerStateLabel("connected")).toBe("已连接");
    expect(peerStateLabel("reconnecting")).toBe("重连中");
    expect(peerStateLabel("failed")).toBe("失败");
    expect(peerStateLabel("closed")).toBe("对端已离开");
  });

  it("one failed peer does not turn the global state into an engine error", () => {
    const base = runningSnapshot([
      peerRow(),
      peerRow({ ip: "10.77.0.3", state: "failed", actions: ["reprime"] }),
    ]);
    const status: EngineStatusSummary = {
      ...base.engine.status!,
      overview: "partial_reconnect",
    };
    const snapshot = { ...base, engine: engine({ phase: "running", status }) };
    const model = hydrate(snapshot);
    expect(model.screen.kind).toBe("running");
    expect(model.snapshot?.engine.phase).toBe("running");
    expect(overviewText(status)).toContain("部分成员");
    expect(primaryAction(model).id).toBe("add-member");
  });

  it("disconnect-all is enabled only with an active session", () => {
    const active = hydrate(runningSnapshot([peerRow()]));
    const action = secondaryActions(active).find(
      (item) => item.id === "disconnect-all",
    );
    expect(action?.enabled).toBe(true);

    const idle = hydrate(
      runningSnapshot([peerRow({ state: "idle", actions: ["reprime"] })]),
    );
    const idleAction = secondaryActions(idle).find(
      (item) => item.id === "disconnect-all",
    );
    expect(idleAction?.enabled).toBe(false);
    expect(idleAction?.reason).toContain("没有活动会话");
  });

  it("row-level disconnect confirmation is explicit", () => {
    let model = hydrate(runningSnapshot([peerRow()]));
    model = setDisconnectConfirmPeer(model, "10.77.0.2");
    expect(model.disconnectConfirmPeer).toBe("10.77.0.2");
    model = setDisconnectConfirmPeer(model, null);
    expect(model.disconnectConfirmPeer).toBe(null);

    const all = setDisconnectAllConfirm(model, true);
    expect(all.disconnectAllConfirm).toBe(true);
    expect(setDisconnectAllConfirm(all, false).disconnectAllConfirm).toBe(false);
  });
});

describe("add-member field validation", () => {
  it("checks receipt, connection text and manual address prefixes", () => {
    expect(receiptIssue("")).toContain("p2pack1:");
    expect(receiptIssue("p2pack1:")).toContain("不完整");
    expect(receiptIssue("p2pack1:ab cd")).toContain("无效字符");
    expect(receiptIssue("p2pack1:AAAA")).toBe(null);

    expect(connectionInviteIssue("")).toContain("p2pnet1:");
    expect(connectionInviteIssue("p2pjoin1:AAAA")).toContain("p2pnet1:");
    expect(connectionInviteIssue("p2pnet1:AAAA")).toBe(null);

    expect(peerAddressIssue("")).toContain("请输入");
    expect(peerAddressIssue("10.77.0.1")).toBe(null);
    expect(peerAddressIssue("10.77.0.255")).toContain("10.77.0.2");
    expect(peerAddressIssue("192.168.1.2")).toContain("10.77.0.2");
  });
});

describe("WebView rebuild recovery", () => {
  it("never picks a recovery target on behalf of two waiting members", () => {
    const waiting = ["10.77.0.2", "10.77.0.3"].map((ip) =>
      peerRow({ ip, state: "pairing", actions: ["cancel_pairing"] }),
    );
    const model = recoverAfterReload(hydrate(runningSnapshot(waiting)), "WebView 重建");
    expect(model.screen.kind).toBe("running");
    expect(model.pairingPeer).toBeNull();
  });

  it("infers the correct lost action from the pairing and reservation state", () => {
    const pairing = peerRow({ state: "pairing", actions: ["cancel_pairing"] });

    const offered = recoverAfterReload(
      hydrate(runningSnapshot([pairing], [reservationRow({ state: "offered" })])),
      "WebView 重建",
    );
    expect(offered.screen).toEqual({ kind: "add-member", step: "lost" });
    expect(offered.lostRecovery).toBe("cancel_reservation_reinvite");
    expect(offered.pairingPeer).toBe("10.77.0.2");

    const acknowledged = recoverAfterReload(
      hydrate(runningSnapshot([pairing], [reservationRow()])),
      "WebView 重建",
    );
    expect(acknowledged.lostRecovery).toBe("regenerate_invite");

    const joiner = recoverAfterReload(
      hydrate(
        runningSnapshot(
          [pairing],
          [reservationRow({ owner: false, state: "offered" })],
        ),
      ),
      "WebView 重建",
    );
    expect(joiner.lostRecovery).toBe("re_paste_invite");
    expect(joiner.addMemberMethod).toBe("paste_invite");
  });

  it("stays on the running console when nothing was pairing", () => {
    const model = recoverAfterReload(
      hydrate(runningSnapshot([peerRow()])),
      "WebView 重建",
    );
    expect(model.screen.kind).toBe("running");
    expect(model.lostRecovery).toBe(null);

    // A gap on the running console must not hijack the screen: no one-time
    // text is on display there.
    const gap = markOneTimeLost(hydrate(runningSnapshot([peerRow()])), "事件缺口");
    expect(gap.screen.kind).toBe("running");
    expect(gap.lostRecovery).toBe(null);
  });
});

describe("offline reservations in the add-member flow", () => {
  it("uses reservations.toml rows when the engine is stopped", () => {
    const stopped = {
      ...stoppedSnapshot,
      offline_reservations: [
        reservationRow({
          state: "offered",
          pending_broadcast: true,
          session: "idle",
        }),
      ],
    };
    expect(reservationCandidates(hydrate(stopped))).toHaveLength(1);

    let model = startAddMember(hydrate(stopped));
    model = chooseAddMemberMethod(model, "invite");
    model = continueAddMember(model);
    expect(model.screen).toEqual({ kind: "add-member", step: "reserve" });
    model = selectReservation(model, "10.77.0.2");
    expect(primaryAction(model).id).toBe("paste-receipt");
    expect(primaryAction(model).enabled).toBe(true);
  });

  it("blocks connection-stage actions while the engine is stopped", () => {
    // A configured joiner cannot reserve offline and has no running engine.
    const joiner = {
      ...stoppedSnapshot,
      config: {
        ...stoppedSnapshot.config!,
        role: "joiner" as const,
        virtual_ip: "10.77.0.2",
        peer_count: 1,
      },
      offline_reservations: [reservationRow({ state: "acknowledged" })],
    };
    let model = startAddMember(hydrate(joiner));
    model = chooseAddMemberMethod(model, "invite");
    model = continueAddMember(model);
    model = selectReservation(model, "10.77.0.2");
    expect(primaryAction(model).id).toBe("create-connection-invite");
    expect(primaryAction(model).enabled).toBe(false);
    expect(primaryAction(model).reason).toContain("引擎");
  });
});

describe("add-member cancellation", () => {
  it("returns to the running console and says the reservation is retained", () => {
    const model = inviteStepModel();
    const cancelled = cancelAddMember(model);
    expect(cancelled.screen.kind).toBe("running");
    expect(cancelled.notice).toContain("预留保留");
  });

  it("counts unsubmitted pairing inputs as wizard-dirty", () => {
    const model = inviteStepModel();
    expect(wizardDirty(model)).toBe(true);
    expect(wizardDirty(hydrate(runningSnapshot()))).toBe(false);
  });
});

describe("invite auto-copy intent", () => {
  it("marks a freshly generated INVITE for auto-copy without submitting or sending", () => {
    let model = inviteStepModel();
    model = awaitInvite(model, "10.77.0.2");
    const invited = enterConnectionInvite(model, "10.77.0.2", "p2pnet1:INV");
    expect(invited.oneTimeInvite).toBe("p2pnet1:INV");
    expect(invited.inviteAutoCopy).toBe("p2pnet1:INV");
    expect(invited.screen).toEqual({ kind: "add-member", step: "invite" });
    // Only an intent to copy: no submission or send step is entered.
    expect(primaryAction(invited).id).not.toBe("invite-sent");
  });

  it("clears the auto-copy intent once the UI has attempted the clipboard write", () => {
    let model = inviteStepModel();
    model = enterConnectionInvite(model, "10.77.0.2", "p2pnet1:INV");
    const cleared = clearInviteAutoCopy(model);
    expect(cleared.inviteAutoCopy).toBeNull();
    expect(cleared.oneTimeInvite).toBe("p2pnet1:INV");
  });

  it("drops the auto-copy intent when the one-time text is lost", () => {
    let model = inviteStepModel();
    model = enterConnectionInvite(model, "10.77.0.2", "p2pnet1:INV");
    const lost = markOneTimeLost(model, "事件流出现缺口");
    expect(lost.inviteAutoCopy).toBeNull();
    expect(lost.oneTimeInvite).toBeNull();
  });
});

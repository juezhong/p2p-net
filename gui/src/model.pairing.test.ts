import { describe, expect, it } from "vitest";

import {
  applyEngineEvent,
  applyEngineView,
  awaitCredential,
  awaitInvite,
  cancelAddMember,
  chooseAddMemberMethod,
  connectionInviteIssue,
  continueAddMember,
  credentialSent,
  finishAddMember,
  hydrate,
  inviteSent,
  markOneTimeLost,
  openManualPairing,
  overviewText,
  peerAddressIssue,
  peerStateLabel,
  primaryAction,
  receiptIssue,
  receiptStepForAddMember,
  recoverAfterReload,
  replySent,
  reservationCandidates,
  secondaryActions,
  selectNewReservation,
  selectReservation,
  setDisconnectAllConfirm,
  setDisconnectConfirmPeer,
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
    expect(model.screen).toEqual({ kind: "add-member", step: "reply" });
    expect(model.oneTimeReply).toBe("p2pnet1:REP");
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

  it("joiner pastes an INVITE and gets a one-time REPLY", () => {
    let model = startAddMember(hydrate(runningSnapshot()));
    model = chooseAddMemberMethod(model, "paste_invite");
    model = continueAddMember(model);
    expect(model.screen).toEqual({ kind: "add-member", step: "paste-invite" });
    expect(primaryAction({ ...model, inviteInput: "p2pnet1:INV" }).id).toBe(
      "generate-reply",
    );
    model = applyEngineEvent(model, {
      seq: "2",
      event: {
        PairingPrompt: { kind: "reply", peer: "10.77.0.1", text: "p2pnet1:REP" },
      },
    });
    expect(model.screen).toEqual({ kind: "add-member", step: "reply" });
    expect(model.pairingPeer).toBe("10.77.0.1");
  });

  it("a connected peer leaves the wizard for the running console", () => {
    let model = inviteStepModel();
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
    let model = inviteStepModel();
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
    joiner = applyEngineEvent(joiner, {
      seq: "2",
      event: {
        PairingPrompt: { kind: "reply", peer: "10.77.0.1", text: "p2pnet1:REP" },
      },
    });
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

import { describe, expect, it, vi } from "vitest";

import {
  applyEngineView,
  acceptPreview,
  beginRecovery,
  beginSavedInvite,
  chooseRole,
  displayNameIssue,
  engineRunning,
  finishReceipt,
  finishRecovery,
  hydrate,
  initialModel,
  joinCredentialIssue,
  networkNameIssue,
  offlineReserveAvailable,
  invitationManager,
  selectNewReservation,
  openDelete,
  openEdit,
  primaryAction,
  receiptStep,
  copyJoinReceipt,
  secondaryActions,
  setClearReservationsConfirm,
  setCloseConfirmOpen,
  setDeleteConfirmed,
  setDiagnostics,
  setStopConfirmOpen,
  startWizard,
  stoppedEngine,
  toggleDiagnostics,
  updateCredential,
  updateLocalDisplayName,
  updateNetworkName,
  wizardDirty,
  type AppSnapshot,
  type EngineView,
} from "./model";

function engine(overrides: Partial<EngineView> = {}): EngineView {
  return { ...stoppedEngine(), ...overrides };
}

function snapshot(overrides: Partial<AppSnapshot> = {}): AppSnapshot {
  return {
    phase: "needs_data_dir",
    data_dir: null,
    default_data_dir: "C:\\app\\data",
    data_dir_error: null,
    config: null,
    config_error: null,
    local_display_name: null,
    version: "0.2.0",
    log_dir: "C:\\app\\logs",
    engine: stoppedEngine(),
    offline_reservations: [],
    reservations_error: null,
    ...overrides,
  };
}

const configured = snapshot({
  phase: "configured",
  data_dir: "D:\\p2p data",
  config: {
    network_name: "home",
    virtual_ip: "10.77.0.1",
    role: "creator",
    peer_count: 0,
    mtu: 1160,
    tun_name: "p2pnet0",
    peers: [],
  },
});

describe("phase mapping", () => {
  it("starts in a loading state with no actions", () => {
    const model = initialModel();
    expect(model.loading).toBe(true);
    expect(primaryAction(model).enabled).toBe(false);
  });

  it("maps backend phases onto screens", () => {
    expect(hydrate(snapshot()).screen).toEqual({ kind: "data-dir" });
    expect(hydrate(snapshot({ phase: "unconfigured" })).screen).toEqual({
      kind: "unconfigured",
    });
    expect(hydrate(configured).screen).toEqual({ kind: "configured" });
    expect(hydrate(snapshot({ phase: "config_invalid" })).screen).toEqual({
      kind: "config-invalid",
    });
  });

  it("seeds the data-directory field with the confirmed path or the default", () => {
    expect(hydrate(snapshot()).dataDirInput).toBe("C:\\app\\data");
    expect(hydrate(configured).dataDirInput).toBe("D:\\p2p data");
  });
});

describe("data directory page", () => {
  it("requires a non-empty path before the explicit confirm", () => {
    let model = hydrate(snapshot());
    expect(primaryAction(model).label).toBe("使用此目录");
    expect(primaryAction(model).enabled).toBe(true);

    model = { ...model, dataDirInput: "   " };
    const action = primaryAction(model);
    expect(action.enabled).toBe(false);
    expect(action.reason).toContain("数据目录");
  });

  it("shows a reselect error without silently using the default", () => {
    const reselect = hydrate(
      snapshot({
        data_dir_error: {
          code: "data_dir.reparse_point",
          category: "config",
          message_zh: "数据目录不能是符号链接或重解析点",
          detail: "D:\\linked",
        },
      }),
    );
    expect(reselect.screen).toEqual({ kind: "data-dir" });
    expect(primaryAction(reselect).enabled).toBe(true);
  });
});

describe("role choice is explicit and has no default", () => {
  it("disables continue until a role is chosen", () => {
    let model = hydrate(snapshot({ phase: "unconfigured" }));
    model = startWizard(model);
    expect(model.screen).toEqual({ kind: "wizard", step: "role" });
    expect(model.role).toBe(null);
    let action = primaryAction(model);
    expect(action.enabled).toBe(false);
    expect(action.reason).toContain("没有默认选项");

    model = chooseRole(model, "create");
    expect(model.screen).toEqual({ kind: "wizard", step: "create" });
    action = primaryAction(model);
    expect(action.enabled).toBe(true);
    expect(model.networkName).toBe("我的网络");
    expect(secondaryActions(hydrate(snapshot({ phase: "unconfigured" }))).map(action => action.id))
      .toContain("change-directory");
  });

  it("choosing join opens the credential step", () => {
    const model = chooseRole(startWizard(hydrate(snapshot({ phase: "unconfigured" }))), "join");
    expect(model.screen).toEqual({ kind: "wizard", step: "join" });
    expect(primaryAction(model)) // empty credential
      .toMatchObject({ enabled: false, reason: expect.stringContaining("p2pjoin1:") });
  });
});

describe("field validation", () => {
  it("requires a network name and rejects control characters", () => {
    expect(networkNameIssue("home")).toBe(null);
    expect(networkNameIssue("  ")).toContain("不能为空");
    expect(networkNameIssue("bad\nname")).toContain("控制字符");
    expect(networkNameIssue("a".repeat(65))).toContain("64");
  });

  it("accepts an optional display name and truncates only in the backend", () => {
    expect(displayNameIssue("")).toBe(null);
    expect(displayNameIssue("Alice")).toBe(null);
    expect(displayNameIssue("bad\nname")).toContain("控制字符");
  });

  it("requires the p2pjoin1 prefix and a base64url body", () => {
    expect(joinCredentialIssue("")).toContain("p2pjoin1:");
    expect(joinCredentialIssue("p2pnet1:abc")).toContain("p2pjoin1:");
    expect(joinCredentialIssue("p2pjoin1:")).toContain("不完整");
    expect(joinCredentialIssue("p2pjoin1:not base64!")).toContain("无效字符");
    expect(joinCredentialIssue("p2pjoin1:AAAA")).toBe(null);
    expect(joinCredentialIssue("  p2pjoin1:AAAA  ")).toBe(null);
  });

  it("identifies a misplaced receipt or connection text before joining", () => {
    const join = chooseRole(startWizard(hydrate(snapshot({ phase: "unconfigured" }))), "join");
    for (const [value, kind] of [
      ["p2pack1:AQEFMDEyMzQ1NjdBQkNERUZHSA", "回执"],
      ["p2pnet1:" + btoa('{"ip":1,"sdk":"P2PR-INV2-AAAA"}'), "连接邀请"],
      ["p2pnet1:" + btoa('{"ip":2,"sdk":"P2PR-REP2-AAAA"}'), "连接应答"],
    ]) {
      const action = primaryAction(updateCredential(join, value));
      expect(action.enabled).toBe(false);
      expect(action.reason).toContain(kind);
    }
  });

  it("gates wizard completion on field validity", () => {
    let model = chooseRole(startWizard(hydrate(snapshot({ phase: "unconfigured" }))), "create");
    model = updateNetworkName(model, "");
    expect(primaryAction(model).enabled).toBe(false);
    model = updateNetworkName(model, "home");
    model = updateLocalDisplayName(model, "bad\nname");
    expect(primaryAction(model).enabled).toBe(false);
    model = updateLocalDisplayName(model, "Alice");
    expect(primaryAction(model).enabled).toBe(true);

    let join = chooseRole(startWizard(hydrate(snapshot({ phase: "unconfigured" }))), "join");
    join = updateCredential(join, "p2pjoin1:AAAA");
    expect(primaryAction(join).enabled).toBe(false);
    const preview = { inviter: "10.77.0.1", assigned: "10.77.0.3" };
    join = acceptPreview(join, "p2pjoin1:AAAA", preview);
    expect(primaryAction(join)).toMatchObject({ id: "complete-join", enabled: true });
    join = updateCredential(join, "p2pjoin1:BBBB");
    expect(primaryAction(acceptPreview(join, "p2pjoin1:AAAA", preview)).enabled).toBe(false);
  });
});

describe("one-time join receipt", () => {
  it("can still be copied after leaving the result, but not after reload or directory change", async () => {
    let model = hydrate(configured);
    model = receiptStep(model, "p2pack1:ONCE");
    expect(model.screen).toEqual({ kind: "wizard", step: "receipt" });
    expect(model.receipt).toBe("p2pack1:ONCE");
    expect(primaryAction(model).label).toBe("启动并进入邀请");
    expect(secondaryActions(model).map(action => action.id)).toContain("finish-receipt");

    model = finishReceipt(model, configured);
    expect(model.screen).toEqual({ kind: "configured" });
    const write = vi.fn();
    await copyJoinReceipt(model, write, () => {});
    expect(write).toHaveBeenCalledWith("p2pack1:ONCE");
    expect(finishReceipt(model, { ...configured, data_dir: "other" }).receipt).toBeNull();

    // A reload from the backend can never restore a one-time receipt.
    expect(hydrate(configured).receipt).toBe(null);
  });
});

describe("configured console", () => {
  it("waits for explicit choice and running engine before entering invitations", () => {
    const saved = receiptStep(hydrate(configured), null);
    expect(primaryAction(saved).id).toBe("invite-after-save");
    expect(primaryAction(finishReceipt(saved, configured)).id).toBe("start-network");
    const waiting = applyEngineView(beginSavedInvite(saved), engine({ phase: "waiting_uac" }));
    expect(waiting.screen.kind).toBe("starting");
    expect(applyEngineView(waiting, engine({ phase: "running" })).screen)
      .toEqual({ kind: "add-member", step: "reserve" });
    for (const phase of ["needs_admin", "engine_error"] as const) {
      const failed = applyEngineView(waiting, engine({ phase }));
      expect(failed.snapshot?.config).toEqual(configured.config);
      expect(applyEngineView(failed, engine({ phase: "running" })).screen.kind).toBe("running");
    }
  });

  it("can copy the join receipt again after the success message expires", async () => {
    vi.useFakeTimers();
    try {
      let model = receiptStep(hydrate(configured), "p2pack1:ONCE");
      const clipboard: string[] = [];
      const copy = () => copyJoinReceipt(model, async text => { clipboard.push(text); },
        update => { model = update(model); });
      await copy();
      expect(model.notice).toContain("复制");
      vi.advanceTimersByTime(2000);
      await copy();
      vi.advanceTimersByTime(1100);
      expect(model.notice).toContain("复制");
      vi.advanceTimersByTime(2000);
      expect(model.notice).toBeNull();
      await copy();
      expect(clipboard).toEqual(Array(3).fill("p2pack1:ONCE"));
      expect(primaryAction(model).id).toBe("invite-after-save");
    } finally {
      vi.useRealTimers();
    }
  });

  it("offers start as the primary action", () => {
    const model = hydrate(configured);
    const action = primaryAction(model);
    expect(action.id).toBe("start-network");
    expect(action.label).toBe("启动网络");
    expect(action.enabled).toBe(true);
  });

  it("offers offline member reservation, modify, delete and diagnostics", () => {
    const model = hydrate(configured);
    expect(secondaryActions(model).map((action) => action.id)).toEqual([
      "add-member-offline",
      "open-edit",
      "open-delete",
      "toggle-diagnostics",
    ]);
  });

  it("loads network settings and rejects member rename without mutating saved values", () => {
    let model = hydrate({ ...configured, local_display_name: "Alice", personal_note: "工作" });
    expect(secondaryActions(model).find(action => action.id === "open-edit")?.label).toBe("网络设置");
    model = openEdit(model);
    expect(model.screen).toEqual({ kind: "edit" });
    expect(model.networkName).toBe("home");
    expect(model.personalNote).toBe("工作");
    const changed = updateNetworkName(model, "other");
    expect(primaryAction(changed).enabled).toBe(true);
    expect(openEdit(changed).networkName).toBe("home");
    const member = openEdit(hydrate({ ...configured, config: { ...configured.config!, role: "joiner" } }));
    expect(primaryAction(updateNetworkName(member, "other")).enabled).toBe(false);
    expect(model.localDisplayName).toBe("Alice");
    expect(primaryAction(model).label).toBe("保存");
  });

  it("deletes only after the second confirmation", () => {
    let model = openDelete(hydrate(configured));
    expect(model.screen).toEqual({ kind: "delete" });
    expect(primaryAction(model).enabled).toBe(false);
    expect(primaryAction(model).reason).toContain("勾选");

    model = setDeleteConfirmed(model, true);
    expect(primaryAction(model).id).toBe("confirm-delete");
    expect(primaryAction(model).enabled).toBe(true);
  });
});

describe("diagnostics overlay", () => {
  it("is read-only data toggled independently of the screen", () => {
    let model = hydrate(configured);
    expect(model.diagnosticsOpen).toBe(false);
    model = toggleDiagnostics(model);
    expect(model.diagnosticsOpen).toBe(true);
    model = setDiagnostics(model, {
      version: "0.2.0",
      phase: "configured",
      data_dir: "D:\\p2p data",
      config_path: "D:\\p2p data\\config.toml",
      reservations_path: "D:\\p2p data\\reservations.toml",
      reservations_present: true,
      log_dir: "C:\\app\\logs",
      local_display_name: "Alice",
      config: configured.config,
      config_error: null,
      data_dir_error: null,
      engine: stoppedEngine(),
      local_reservations: [],
      reservations_error: null,
      engine_log_tail: null,
    });
    expect(model.diagnostics?.config_path).toContain("config.toml");
    expect(model.diagnostics?.reservations_present).toBe(true);
    const current = engine({ phase: "running", instance_id: "new", event_seq: "18446744073709551615" });
    model = applyEngineView(model, current);
    expect(model.diagnostics?.engine.event_seq).toBe("18446744073709551615");
    const late = model.diagnostics!;
    model = applyEngineView(model, engine({ ...current, instance_id: "next", event_seq: "1" }));
    model = setDiagnostics(model, { ...late, engine_log_tail: "previous run" });
    expect(model.diagnostics?.engine_log_tail).toBeNull();
    expect(model.diagnostics?.engine.event_seq).toBe("1");
    expect(model.diagnostics?.engine.instance_id).toBe("next");
    model = toggleDiagnostics(model);
    expect(model.diagnosticsOpen).toBe(false);
  });
});

describe("engine lifecycle screens", () => {
  it("maps every engine phase without skipping states", () => {
    expect(
      hydrate({ ...configured, engine: engine({ phase: "waiting_uac" }) }).screen,
    ).toEqual({ kind: "starting", waitingUac: true });
    expect(
      hydrate({ ...configured, engine: engine({ phase: "starting" }) }).screen,
    ).toEqual({ kind: "starting", waitingUac: false });
    expect(
      hydrate({ ...configured, engine: engine({ phase: "running" }) }).screen,
    ).toEqual({ kind: "running" });
    expect(
      hydrate({ ...configured, engine: engine({ phase: "stopping" }) }).screen,
    ).toEqual({ kind: "stopping" });
    expect(
      hydrate({ ...configured, engine: engine({ phase: "needs_admin" }) }).screen,
    ).toEqual({ kind: "needs-admin" });
    expect(
      hydrate({ ...configured, engine: engine({ phase: "engine_error" }) }).screen,
    ).toEqual({ kind: "engine-error" });
  });

  it("waiting for UAC disables every other action", () => {
    const model = hydrate({
      ...configured,
      engine: engine({ phase: "waiting_uac" }),
    });
    expect(primaryAction(model).label).toContain("等待管理员授权");
    expect(primaryAction(model).enabled).toBe(false);
    expect(primaryAction(model).reason).toContain("允许");
  });

  it("running exposes add-member and disconnect-all", () => {
    const model = hydrate({
      ...configured,
      engine: engine({
        phase: "running",
        engine_pid: 4242,
        engine_version: "0.2.0",
        instance_id: "a".repeat(32),
        event_seq: "12",
        status: {
          engine_state: "running",
          peer_total: 0,
          peer_connected: 0,
          unpersisted_peers: 0,
          drop_unknown_address: 0,
          drop_peer_offline: 0,
          drop_invalid: 0,
          peers: [],
          reservations: [],
          overview: "no_members",
        },
      }),
    });
    const primary = primaryAction(model);
    expect(primary.id).toBe("add-member");
    expect(primary.enabled).toBe(true);
    expect(primary.reason).toBe(null);
    expect(secondaryActions(model).map((action) => action.id)).toEqual([
      "disconnect-all",
      "stop-network",
      "toggle-diagnostics",
    ]);
    expect(secondaryActions(model)[0]?.enabled).toBe(false);
  });

  it("needs-admin offers a retry and keeps the configuration", () => {
    const model = hydrate({
      ...configured,
      engine: engine({
        phase: "needs_admin",
        message: {
          code: "uac.cancelled",
          category: "uac",
          message_zh: "需要管理员授权才能启动网络",
          detail: null,
        },
      }),
    });
    expect(model.snapshot?.config?.network_name).toBe("home");
    const primary = primaryAction(model);
    expect(primary.id).toBe("start-network");
    expect(primary.label).toBe("重新请求授权");
    expect(primary.enabled).toBe(true);
    expect(secondaryActions(model).map((action) => action.id)).toContain(
      "dismiss-engine-notice",
    );
  });

  it("engine error never auto-restarts and offers detail/restart/quit", () => {
    const model = hydrate({
      ...configured,
      engine: engine({
        phase: "engine_error",
        message: {
          code: "engine.runtime_fatal",
          category: "engine",
          message_zh: "引擎运行时发生致命错误",
          detail: "退出码 14",
        },
      }),
    });
    expect(primaryAction(model).id).toBe("show-engine-error");
    expect(secondaryActions(model).map((action) => action.id)).toEqual([
      "start-network",
      "quit-app",
      "toggle-diagnostics",
    ]);
  });

  it("stopping disables actions and surfaces a stop timeout honestly", () => {
    let model = hydrate({
      ...configured,
      engine: engine({ phase: "stopping" }),
    });
    expect(primaryAction(model).enabled).toBe(false);
    expect(primaryAction(model).label).toContain("停止中");

    model = hydrate({
      ...configured,
      engine: engine({
        phase: "stopping",
        stop_timeout: true,
        message: {
          code: "engine.stop_timeout",
          category: "engine",
          message_zh: "引擎未退出，可能仍在清理虚拟网卡与路由",
          detail: null,
        },
      }),
    });
    expect(primaryAction(model).reason).toContain("未退出");
    expect(primaryAction(model)).toMatchObject({ id: "check-engine", enabled: true });
    expect(applyEngineView(model, stoppedEngine()).screen.kind).toBe("configured");
  });

  it("applying a pushed engine view updates the screen and event sequence", () => {
    const model = hydrate(configured);
    const running = applyEngineView(
      model,
      engine({ phase: "running", event_seq: "1" }),
    );
    expect(running.screen.kind).toBe("running");
    expect(running.snapshot?.engine.event_seq).toBe("1");
  });

  it("a pushed engine view does not replace non-engine screens", () => {
    const wizard = startWizard(hydrate(snapshot({ phase: "unconfigured" })));
    const applied = applyEngineView(wizard, engine({ phase: "running" }));
    expect(applied.screen.kind).toBe("wizard");
  });
});

describe("offline reservation gate", () => {
  it("is available only for the initial creator without peers while stopped", () => {
    expect(offlineReserveAvailable(hydrate(configured))).toBe(true);

    const withPeer = {
      ...configured,
      config: { ...configured.config!, peer_count: 1 },
    };
    expect(offlineReserveAvailable(hydrate(withPeer))).toBe(false);

    const joiner = {
      ...configured,
      config: {
        ...configured.config!,
        role: "joiner" as const,
        virtual_ip: "10.77.0.2",
      },
    };
    expect(offlineReserveAvailable(hydrate(joiner))).toBe(false);

    const running = {
      ...configured,
      engine: engine({ phase: "running" }),
    };
    expect(offlineReserveAvailable(hydrate(running))).toBe(false);
    expect(engineRunning(hydrate(running))).toBe(true);
  });

  it("lets creator .5 reserve .1 without granting the same ability to a joiner at .1", () => {
    const creator = hydrate({ ...configured, config: { ...configured.config!, virtual_ip: "10.77.0.5" } });
    expect(offlineReserveAvailable(creator)).toBe(true);
    const invite = selectNewReservation(invitationManager(creator));
    for (const requestedIp of ["", "10.77.0.1", "10.77.0.254"]) {
      expect(primaryAction({ ...invite, requestedIp })).toMatchObject({ id: "reserve-new", enabled: true });
    }
    for (const requestedIp of ["10.77.0.0", "10.77.0.5", "10.77.0.255", "10.77.1.1"]) {
      expect(primaryAction({ ...invite, requestedIp }).enabled).toBe(false);
    }
    expect(offlineReserveAvailable(hydrate({ ...configured, config: { ...configured.config!, role: "joiner" } }))).toBe(false);
  });

  it("hides the offline action when the reservation file is corrupt", () => {
    const corrupted = hydrate({
      ...configured,
      reservations_error: {
        code: "config.reservation_store",
        category: "config",
        message_zh: "预留文件无法读取",
        detail: null,
      },
    });
    expect(offlineReserveAvailable(corrupted)).toBe(false);
    expect(
      secondaryActions(corrupted).map((action) => action.id),
    ).not.toContain("add-member-offline");
  });
});

describe("recovery screen", () => {
  it("disables every operation until reconciliation finishes", () => {
    let model = beginRecovery(hydrate({ ...configured, engine: engine({ phase: "running" }) }));
    expect(model.screen).toEqual({ kind: "recovering" });
    expect(primaryAction(model).enabled).toBe(false);
    expect(primaryAction(model).reason).toContain("对账");
    expect(secondaryActions(model)).toEqual([]);

    model = finishRecovery(model);
    expect(model.screen.kind).toBe("running");
  });
});

describe("diagnostics actions", () => {
  it("requires an explicit confirmation before clearing reservations", () => {
    let model = hydrate(configured);
    model = setClearReservationsConfirm(model, true);
    expect(model.clearReservationsConfirm).toBe(true);
    model = setClearReservationsConfirm(model, false);
    expect(model.clearReservationsConfirm).toBe(false);
  });
});

describe("engine error details", () => {
  it("keeps the exit code and error code for the error page", () => {
    const model = hydrate({
      ...configured,
      engine: engine({
        phase: "engine_error",
        exit_code: 14,
        message: {
          code: "engine.runtime_fatal",
          category: "engine",
          message_zh: "引擎运行时发生致命错误",
          detail: "退出码 14",
        },
      }),
    });
    expect(model.snapshot?.engine.exit_code).toBe(14);
    expect(model.snapshot?.engine.message?.code).toBe("engine.runtime_fatal");
  });
});

describe("confirmation dialogs", () => {
  it("records the close kind and stop confirmation", () => {
    let model = setCloseConfirmOpen(
      hydrate(configured),
      true,
      "engine",
      "停止网络并退出？",
      "将断开所有成员、删除虚拟网卡与路由。",
    );
    expect(model.closeConfirmOpen).toBe(true);
    expect(model.closeConfirmKind).toBe("engine");
    expect(model.closeConfirmTitle).toContain("停止网络");
    model = setCloseConfirmOpen(model, false);
    expect(model.closeConfirmOpen).toBe(false);

    const stopped = setStopConfirmOpen(model, true);
    expect(stopped.stopConfirmOpen).toBe(true);
    expect(setStopConfirmOpen(stopped, false).stopConfirmOpen).toBe(false);
  });
});

describe("close confirmation", () => {
  it("is only needed while the wizard holds unsubmitted input", () => {
    expect(wizardDirty(hydrate(snapshot()))).toBe(false);
    let model = startWizard(hydrate(snapshot({ phase: "unconfigured" })));
    expect(wizardDirty(model)).toBe(false);
    model = chooseRole(model, "create");
    expect(wizardDirty(model)).toBe(true);
    model = updateNetworkName(model, "home");
    expect(wizardDirty(model)).toBe(true);

    let join = chooseRole(startWizard(hydrate(snapshot({ phase: "unconfigured" }))), "join");
    join = receiptStep(join, "p2pack1:ONCE");
    expect(wizardDirty(join)).toBe(false);
    expect(wizardDirty(hydrate(configured))).toBe(false);
  });
});

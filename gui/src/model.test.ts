import { describe, expect, it } from "vitest";

import {
  chooseRole,
  displayNameIssue,
  finishReceipt,
  hydrate,
  initialModel,
  joinCredentialIssue,
  networkNameIssue,
  openDelete,
  openEdit,
  primaryAction,
  receiptStep,
  secondaryActions,
  setDeleteConfirmed,
  setDiagnostics,
  startWizard,
  toggleDiagnostics,
  updateCredential,
  updateLocalDisplayName,
  updateNetworkName,
  wizardDirty,
  type AppSnapshot,
} from "./model";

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
    expect(model.networkName).toBe("p2p");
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
    expect(primaryAction(join).enabled).toBe(true);
  });
});

describe("one-time join receipt", () => {
  it("is shown only in the receipt step and cleared afterwards", () => {
    let model = chooseRole(startWizard(hydrate(snapshot({ phase: "unconfigured" }))), "join");
    model = receiptStep(model, "p2pack1:ONCE");
    expect(model.screen).toEqual({ kind: "wizard", step: "receipt" });
    expect(model.receipt).toBe("p2pack1:ONCE");
    expect(primaryAction(model).label).toBe("我已记录回执");

    model = finishReceipt(model, configured);
    expect(model.screen).toEqual({ kind: "configured" });
    expect(model.receipt).toBe(null);

    // A reload from the backend can never restore a one-time receipt.
    expect(hydrate(configured).receipt).toBe(null);
  });
});

describe("configured console", () => {
  it("disables start with an explicit ticket-058 reason", () => {
    const model = hydrate(configured);
    const action = primaryAction(model);
    expect(action.label).toBe("启动网络");
    expect(action.enabled).toBe(false);
    expect(action.reason).toContain("058");
  });

  it("offers modify, delete and diagnostics as secondary actions", () => {
    const model = hydrate(configured);
    expect(secondaryActions(model).map((action) => action.id)).toEqual([
      "open-edit",
      "open-delete",
      "toggle-diagnostics",
    ]);
  });

  it("opens the edit screen for the display name and peers", () => {
    let model = hydrate({ ...configured, local_display_name: "Alice" });
    model = openEdit(model);
    expect(model.screen).toEqual({ kind: "edit" });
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
    });
    expect(model.diagnostics?.config_path).toContain("config.toml");
    expect(model.diagnostics?.reservations_present).toBe(true);
    model = toggleDiagnostics(model);
    expect(model.diagnosticsOpen).toBe(false);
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

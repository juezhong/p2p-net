// Pure frontend state machine mirroring SPEC §18.7 (ticket 057 slice).
//
// Every screen exposes exactly one primary action; unavailable actions carry an
// explicit reason instead of silently disappearing. This module has no DOM or
// Tauri dependency, so vitest exercises it directly.

export type Phase =
  | "needs_data_dir"
  | "unconfigured"
  | "configured"
  | "config_invalid";

export type Role = "create" | "join";

/** Engine lifecycle (SPEC §18.7.2). */
export type EnginePhase =
  | "stopped"
  | "waiting_uac"
  | "starting"
  | "running"
  | "stopping"
  | "needs_admin"
  | "engine_error";

export interface EngineStatusSummary {
  engine_state: string;
  peer_total: number;
  peer_connected: number;
  unpersisted_peers: number;
  drop_unknown_address: number;
  drop_peer_offline: number;
  drop_invalid: number;
}

export interface EngineView {
  phase: EnginePhase;
  message: UiError | null;
  engine_pid: number | null;
  engine_version: string | null;
  instance_id: string | null;
  event_seq: string | null;
  stop_timeout: boolean;
  status: EngineStatusSummary | null;
}

/** Baseline engine view for snapshots produced before an engine starts. */
export function stoppedEngine(): EngineView {
  return {
    phase: "stopped",
    message: null,
    engine_pid: null,
    engine_version: null,
    instance_id: null,
    event_seq: null,
    stop_timeout: false,
    status: null,
  };
}

export interface UiError {
  code: string;
  category: string;
  message_zh: string;
  detail?: string | null;
}

export interface ConfigSummary {
  network_name: string;
  virtual_ip: string;
  role: "creator" | "joiner";
  peer_count: number;
  mtu: number;
  tun_name: string;
  peers: PeerSummary[];
}

export interface PeerSummary {
  ip: string;
  label: string | null;
}

export interface AppSnapshot {
  phase: Phase;
  data_dir: string | null;
  default_data_dir: string;
  data_dir_error: UiError | null;
  config: ConfigSummary | null;
  config_error: UiError | null;
  local_display_name: string | null;
  version: string;
  log_dir: string;
  engine: EngineView;
}

export interface Diagnostics {
  version: string;
  phase: Phase;
  data_dir: string | null;
  config_path: string | null;
  reservations_path: string | null;
  reservations_present: boolean;
  log_dir: string;
  local_display_name: string | null;
  config: ConfigSummary | null;
  config_error: UiError | null;
  data_dir_error: UiError | null;
  engine: EngineView;
  engine_log_tail: string | null;
}

export interface DataDirCheck {
  path: string;
  valid: boolean;
  error: UiError | null;
}

export interface JoinOutcome {
  snapshot: AppSnapshot;
  receipt: string;
}

export type Screen =
  | { kind: "loading" }
  | { kind: "data-dir" }
  | { kind: "unconfigured" }
  | { kind: "configured" }
  | { kind: "config-invalid" }
  | { kind: "starting"; waitingUac: boolean }
  | { kind: "running" }
  | { kind: "stopping" }
  | { kind: "needs-admin" }
  | { kind: "engine-error" }
  | { kind: "wizard"; step: "role" | "create" | "join" | "receipt" }
  | { kind: "edit" }
  | { kind: "delete" };

/** Close-confirmation variants the backend can request. */
export type CloseKind = "wizard" | "engine" | "engine_error";

export interface Action {
  id: string;
  label: string;
  enabled: boolean;
  reason: string | null;
}

export interface Model {
  snapshot: AppSnapshot | null;
  screen: Screen;
  loading: boolean;
  busy: boolean;
  error: UiError | null;
  dataDirInput: string;
  dataDirError: UiError | null;
  role: Role | null;
  networkName: string;
  localDisplayName: string;
  credential: string;
  receipt: string | null;
  deleteConfirmed: boolean;
  diagnosticsOpen: boolean;
  diagnostics: Diagnostics | null;
  closeConfirmOpen: boolean;
  closeConfirmKind: CloseKind;
  closeConfirmTitle: string;
  closeConfirmMessage: string;
  stopConfirmOpen: boolean;
}

const DEFAULT_NETWORK_NAME = "p2p";
const MAX_NETWORK_NAME_CHARS = 64;
const CONTROL_CHARS = /[\u0000-\u001f\u007f]/;

export function initialModel(): Model {
  return {
    snapshot: null,
    screen: { kind: "loading" },
    loading: true,
    busy: false,
    error: null,
    dataDirInput: "",
    dataDirError: null,
    role: null,
    networkName: DEFAULT_NETWORK_NAME,
    localDisplayName: "",
    credential: "",
    receipt: null,
    deleteConfirmed: false,
    diagnosticsOpen: false,
    diagnostics: null,
    closeConfirmOpen: false,
    closeConfirmKind: "wizard",
    closeConfirmTitle: "丢弃未提交的输入并退出？",
    closeConfirmMessage: "配置向导中的输入尚未提交，退出后无法恢复。",
    stopConfirmOpen: false,
  };
}

/** Rebuild state from a backend snapshot. One-time receipts are dropped. */
export function hydrate(snapshot: AppSnapshot): Model {
  return {
    ...initialModel(),
    snapshot,
    loading: false,
    screen: screenForSnapshot(snapshot),
    dataDirInput: snapshot.data_dir ?? snapshot.default_data_dir,
    dataDirError: snapshot.data_dir_error,
    localDisplayName: snapshot.local_display_name ?? "",
  };
}

export function screenForSnapshot(snapshot: AppSnapshot): Screen {
  switch (snapshot.phase) {
    case "needs_data_dir":
      return { kind: "data-dir" };
    case "unconfigured":
      return { kind: "unconfigured" };
    case "config_invalid":
      return { kind: "config-invalid" };
    case "configured":
      break;
  }
  switch (snapshot.engine.phase) {
    case "stopped":
      return { kind: "configured" };
    case "waiting_uac":
      return { kind: "starting", waitingUac: true };
    case "starting":
      return { kind: "starting", waitingUac: false };
    case "running":
      return { kind: "running" };
    case "stopping":
      return { kind: "stopping" };
    case "needs_admin":
      return { kind: "needs-admin" };
    case "engine_error":
      return { kind: "engine-error" };
  }
}

/** Merge a pushed engine view into the snapshot without losing screens that
 * are not engine-owned (data directory, wizard, edit, delete). */
export function applyEngineView(model: Model, engine: EngineView): Model {
  if (!model.snapshot) {
    return model;
  }
  const snapshot = { ...model.snapshot, engine };
  const engineOwned = [
    "configured",
    "starting",
    "running",
    "stopping",
    "needs-admin",
    "engine-error",
  ].includes(model.screen.kind);
  return {
    ...model,
    snapshot,
    screen: engineOwned ? screenForSnapshot(snapshot) : model.screen,
  };
}

export function setEngineEventSeq(model: Model, seq: string): Model {
  if (!model.snapshot) {
    return model;
  }
  return {
    ...model,
    snapshot: {
      ...model.snapshot,
      engine: { ...model.snapshot.engine, event_seq: seq },
    },
  };
}

export function startWizard(model: Model): Model {
  return {
    ...model,
    screen: { kind: "wizard", step: "role" },
    role: null,
    networkName: DEFAULT_NETWORK_NAME,
    credential: "",
    receipt: null,
    deleteConfirmed: false,
    error: null,
  };
}

export function chooseRole(model: Model, role: Role): Model {
  return {
    ...model,
    role,
    screen: { kind: "wizard", step: role === "create" ? "create" : "join" },
  };
}

export function cancelWizard(model: Model): Model {
  return model.snapshot ? hydrate(model.snapshot) : initialModel();
}

export function updateNetworkName(model: Model, value: string): Model {
  return { ...model, networkName: value };
}

export function updateLocalDisplayName(model: Model, value: string): Model {
  return { ...model, localDisplayName: value };
}

export function updateCredential(model: Model, value: string): Model {
  return { ...model, credential: value };
}

/** Enter the one-time receipt step after the config has been written. */
export function receiptStep(model: Model, receipt: string): Model {
  return { ...model, screen: { kind: "wizard", step: "receipt" }, receipt, busy: false };
}

/** Leave the receipt step for the configured console, discarding the text. */
export function finishReceipt(_model: Model, snapshot: AppSnapshot): Model {
  return hydrate(snapshot);
}

export function openEdit(model: Model): Model {
  return {
    ...model,
    screen: { kind: "edit" },
    localDisplayName: model.snapshot?.local_display_name ?? "",
    error: null,
  };
}

export function openDelete(model: Model): Model {
  return {
    ...model,
    screen: { kind: "delete" },
    deleteConfirmed: false,
    error: null,
  };
}

export function setDeleteConfirmed(model: Model, confirmed: boolean): Model {
  return { ...model, deleteConfirmed: confirmed };
}

export function toggleDiagnostics(model: Model): Model {
  return { ...model, diagnosticsOpen: !model.diagnosticsOpen };
}

export function setDiagnostics(model: Model, diagnostics: Diagnostics): Model {
  return { ...model, diagnostics };
}

export function setBusy(model: Model, busy: boolean): Model {
  return { ...model, busy };
}

export function setError(model: Model, error: UiError | null): Model {
  return { ...model, error };
}

export function setDataDirInput(model: Model, value: string): Model {
  return { ...model, dataDirInput: value };
}

export function setDataDirError(model: Model, error: UiError | null): Model {
  return { ...model, dataDirError: error };
}

export function setCloseConfirmOpen(
  model: Model,
  open: boolean,
  kind: CloseKind = "wizard",
  title = "停止网络并退出？",
  message = "将断开所有成员、删除虚拟网卡与路由。",
): Model {
  return {
    ...model,
    closeConfirmOpen: open,
    closeConfirmKind: kind,
    closeConfirmTitle: title,
    closeConfirmMessage: message,
  };
}

export function setStopConfirmOpen(model: Model, open: boolean): Model {
  return { ...model, stopConfirmOpen: open };
}

export function networkNameIssue(value: string): string | null {
  const text = value.trim();
  if (text === "") {
    return "网络名不能为空";
  }
  if ([...text].length > MAX_NETWORK_NAME_CHARS) {
    return "网络名最多 64 个字符";
  }
  if (CONTROL_CHARS.test(text)) {
    return "网络名不能包含控制字符";
  }
  return null;
}

/** Optional display name: empty is valid (clears the override). */
export function displayNameIssue(value: string): string | null {
  if (CONTROL_CHARS.test(value)) {
    return "显示名不能包含控制字符";
  }
  return null;
}

export function joinCredentialIssue(value: string): string | null {
  const text = value.trim();
  if (text === "") {
    return "请粘贴以 p2pjoin1: 开头的入网凭证";
  }
  const prefix = "p2pjoin1:";
  if (!text.startsWith(prefix)) {
    return "入网凭证必须以 p2pjoin1: 开头";
  }
  const body = text.slice(prefix.length).replace(/=+$/, "");
  if (body === "") {
    return "入网凭证格式不完整";
  }
  if (!/^[A-Za-z0-9_-]+$/.test(body)) {
    return "入网凭证包含无效字符";
  }
  return null;
}

export function primaryAction(model: Model): Action {
  switch (model.screen.kind) {
    case "loading":
      return action("none", "加载中", false, "正在读取配置");
    case "data-dir": {
      const empty = model.dataDirInput.trim() === "";
      return action(
        "confirm-data-dir",
        "使用此目录",
        !empty && !model.busy,
        empty ? "请选择数据目录" : model.busy ? "正在校验数据目录" : null,
      );
    }
    case "unconfigured":
      return action(
        "start-wizard",
        "开始配置",
        !model.busy,
        model.busy ? "正在处理" : null,
      );
    case "configured":
      return action(
        "start-network",
        "启动网络",
        !model.busy,
        model.busy ? "正在启动" : null,
      );
    case "starting":
      return action(
        "none",
        model.screen.waitingUac ? "等待管理员授权…" : "启动中…",
        false,
        model.screen.waitingUac
          ? "请在系统弹窗中选择“允许”"
          : "引擎正在创建虚拟网卡",
      );
    case "running":
      return action(
        "add-member",
        "添加成员",
        false,
        "配对由票 059 实现",
      );
    case "needs-admin":
      return action(
        "start-network",
        "重新请求授权",
        !model.busy,
        model.busy ? "正在请求授权" : null,
      );
    case "engine-error":
      return action("show-engine-error", "查看详情", true, null);
    case "stopping":
      return action(
        "none",
        "停止中…",
        false,
        model.snapshot?.engine.stop_timeout
          ? "引擎未退出，可能仍在清理"
          : "正在清理虚拟网卡与路由",
      );
    case "config-invalid":
      return action(
        "open-delete",
        "删除无法读取的配置",
        !model.busy,
        model.busy ? "正在处理" : null,
      );
    case "wizard": {
      switch (model.screen.step) {
        case "role": {
          const chosen = model.role !== null;
          return action(
            "wizard-continue",
            "继续",
            chosen && !model.busy,
            chosen
              ? model.busy
                ? "正在处理"
                : null
              : "请先选择创建网络或加入网络（没有默认选项）",
          );
        }
        case "create": {
          const issue =
            networkNameIssue(model.networkName) ??
            displayNameIssue(model.localDisplayName);
          return action(
            "complete-create",
            "完成配置",
            issue === null && !model.busy,
            issue ?? (model.busy ? "正在写入配置" : null),
          );
        }
        case "join": {
          const issue = joinCredentialIssue(model.credential);
          return action(
            "complete-join",
            "完成配置",
            issue === null && !model.busy,
            issue ?? (model.busy ? "正在写入配置" : null),
          );
        }
        case "receipt":
          return action(
            "finish-receipt",
            "我已记录回执",
            !model.busy,
            model.busy ? "正在处理" : null,
          );
      }
    }
    case "edit": {
      const issue = displayNameIssue(model.localDisplayName);
      return action(
        "save-edit",
        "保存",
        issue === null && !model.busy,
        issue ?? (model.busy ? "正在保存" : null),
      );
    }
    case "delete":
      return action(
        "confirm-delete",
        "确认删除配置",
        model.deleteConfirmed && !model.busy,
        model.deleteConfirmed
          ? model.busy
            ? "正在删除"
            : null
          : "请先勾选确认删除",
      );
  }
}

export function secondaryActions(model: Model): Action[] {
  const enabled = !model.busy;
  switch (model.screen.kind) {
    case "loading":
      return [];
    case "data-dir":
      return [action("quit-app", "退出", enabled, null)];
    case "unconfigured":
      return [action("toggle-diagnostics", "诊断", enabled, null)];
    case "configured":
      return [
        action("open-edit", "修改配置", enabled, null),
        action("open-delete", "删除配置", enabled, null),
        action("toggle-diagnostics", "诊断", enabled, null),
      ];
    case "starting":
    case "stopping":
      return [action("toggle-diagnostics", "诊断", true, null)];
    case "running":
      return [
        action("stop-network", "停止网络", !model.busy, model.busy ? "正在停止" : null),
        action("toggle-diagnostics", "诊断", true, null),
      ];
    case "needs-admin":
      return [
        action("toggle-diagnostics", "查看原因", true, null),
        action("dismiss-engine-notice", "返回主控台", !model.busy, null),
      ];
    case "engine-error":
      return [
        action("start-network", "重启引擎（再次 UAC）", !model.busy, null),
        action("quit-app", "退出", !model.busy, null),
        action("toggle-diagnostics", "诊断", true, null),
      ];
    case "config-invalid":
      return [action("toggle-diagnostics", "诊断", enabled, null)];
    case "wizard":
      return [action("cancel-wizard", "取消", enabled, null)];
    case "edit":
      return [action("cancel-edit", "取消", enabled, null)];
    case "delete":
      return [action("cancel-delete", "取消", enabled, null)];
  }
}

/** Whether closing the window would discard unsubmitted wizard input. */
export function wizardDirty(model: Model): boolean {
  if (model.screen.kind !== "wizard" || model.screen.step === "receipt") {
    return false;
  }
  return (
    model.role !== null ||
    model.networkName.trim() !== DEFAULT_NETWORK_NAME ||
    model.localDisplayName.trim() !== "" ||
    model.credential.trim() !== ""
  );
}

function action(
  id: string,
  label: string,
  enabled: boolean,
  reason: string | null,
): Action {
  return { id, label, enabled, reason };
}

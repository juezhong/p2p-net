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
  | { kind: "wizard"; step: "role" | "create" | "join" | "receipt" }
  | { kind: "edit" }
  | { kind: "delete" };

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
  };
}

/** Rebuild state from a backend snapshot. One-time receipts are dropped. */
export function hydrate(snapshot: AppSnapshot): Model {
  return {
    ...initialModel(),
    snapshot,
    loading: false,
    screen: screenForPhase(snapshot.phase),
    dataDirInput: snapshot.data_dir ?? snapshot.default_data_dir,
    dataDirError: snapshot.data_dir_error,
    localDisplayName: snapshot.local_display_name ?? "",
  };
}

export function screenForPhase(phase: Phase): Screen {
  switch (phase) {
    case "needs_data_dir":
      return { kind: "data-dir" };
    case "unconfigured":
      return { kind: "unconfigured" };
    case "configured":
      return { kind: "configured" };
    case "config_invalid":
      return { kind: "config-invalid" };
  }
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

export function setCloseConfirmOpen(model: Model, open: boolean): Model {
  return { ...model, closeConfirmOpen: open };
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
        false,
        "引擎尚未接入（由票 058 实现）",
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

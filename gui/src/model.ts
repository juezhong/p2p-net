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
  peers: PeerRow[];
  reservations: ReservationRow[];
  overview: SessionOverview;
}

/** Per-peer session sub-state (SPEC §18.7.3). */
export type SessionState =
  | "idle"
  | "pairing"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "failed"
  | "closed";

/** Row-level action offered by the backend. */
export type PeerActionId = "reprime" | "cancel_pairing" | "disconnect";

/** One peer row; statistics only, never a one-time pairing text. */
export interface PeerRow {
  ip: string;
  label: string | null;
  state: SessionState;
  rtt_ms: number | null;
  sent_packets: number;
  received_packets: number;
  sent_bytes: number;
  received_bytes: number;
  drop_total: number;
  effective_mtu: number;
  last_failure: UiError | null;
  remote_left: string | null;
  unpersisted: boolean;
  actions: PeerActionId[];
}

/** One engine-reported reservation (inviter selection). */
export interface ReservationRow {
  assigned: string;
  inviter: string;
  state: "offered" | "acknowledged" | "released";
  session: SessionState;
  owner: boolean;
  persisted: boolean;
  pending_broadcast: boolean;
}

/** Running-console overview. A single failed peer never escalates the phase. */
export type SessionOverview =
  | "no_members"
  | "connecting"
  | "connected"
  | "partial_reconnect"
  | "reconnecting"
  | "members_failed";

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
  | { kind: "add-member"; step: AddMemberStep }
  | { kind: "edit" }
  | { kind: "delete" };

/** Add-member flow steps (SPEC §18.7.5). */
export type AddMemberStep =
  | "method"
  | "reserve"
  | "await-credential"
  | "join-credential"
  | "await-receipt"
  | "await-invite"
  | "invite"
  | "await-reply"
  | "paste-invite"
  | "reply"
  | "await-confirmation"
  | "manual"
  | "lost";

/** Explicit add-member entry choice; `null` until the user picks one. */
export type AddMemberMethod = "invite" | "paste_invite";

/** Explicit reservation choice; never defaulted. */
export type ReservationSelection =
  | { kind: "existing"; assigned: string }
  | { kind: "new" }
  | null;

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
  /** Explicit add-member entry choice; `null` means "not chosen yet". */
  addMemberMethod: AddMemberMethod | null;
  /** Explicit reservation choice for the inviter flow. */
  reservationSelection: ReservationSelection;
  /** One-time texts; never serialized and never restored from a snapshot. */
  oneTimeJoinCredential: string | null;
  oneTimeInvite: string | null;
  oneTimeReply: string | null;
  /** Address the current pairing belongs to. */
  pairingPeer: string | null;
  /** Why a one-time text can no longer be shown, if it was lost. */
  lostReason: string | null;
  /** Step whose one-time text was lost; controls honest recovery actions. */
  lostFromStep: AddMemberStep | null;
  /** Inputs typed into the add-member flow. */
  receiptInput: string;
  inviteInput: string;
  replyInput: string;
  manualPeer: string;
  /** Non-error notice (cancelled pairing, connected, lost text). */
  notice: string | null;
  /** Row-level disconnect confirmation target. */
  disconnectConfirmPeer: string | null;
  /** "Disconnect all" confirmation. */
  disconnectAllConfirm: boolean;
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
    addMemberMethod: null,
    reservationSelection: null,
    oneTimeJoinCredential: null,
    oneTimeInvite: null,
    oneTimeReply: null,
    pairingPeer: null,
    lostReason: null,
    lostFromStep: null,
    receiptInput: "",
    inviteInput: "",
    replyInput: "",
    manualPeer: "",
    notice: null,
    disconnectConfirmPeer: null,
    disconnectAllConfirm: false,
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

/** Merge a fresh backend snapshot without discarding a user-owned screen. */
export function applySnapshot(model: Model, snapshot: AppSnapshot): Model {
  if (!model.snapshot) {
    return hydrate(snapshot);
  }
  const preserved = ["wizard", "add-member", "edit", "delete"].includes(
    model.screen.kind,
  );
  return {
    ...model,
    snapshot,
    screen: preserved ? model.screen : screenForSnapshot(snapshot),
  };
}

/** Engine status summary, when the engine reported one. */
export function engineStatus(model: Model): EngineStatusSummary | null {
  return model.snapshot?.engine.status ?? null;
}

/** Peer rows from the last snapshot. */
export function peerRows(model: Model): PeerRow[] {
  return engineStatus(model)?.peers ?? [];
}

/** Active local owner reservations usable by the inviter step. */
export function reservationCandidates(model: Model): ReservationRow[] {
  return (engineStatus(model)?.reservations ?? []).filter(
    (row) => row.owner && row.state !== "released",
  );
}

/** The explicitly selected reservation row, if it is still selectable. */
export function selectedReservation(model: Model): ReservationRow | null {
  if (model.reservationSelection?.kind !== "existing") {
    return null;
  }
  const assigned = model.reservationSelection.assigned;
  return reservationCandidates(model).find((row) => row.assigned === assigned) ?? null;
}

function clearOneTime(model: Model): Model {
  return {
    ...model,
    oneTimeJoinCredential: null,
    oneTimeInvite: null,
    oneTimeReply: null,
    lostReason: null,
    lostFromStep: null,
  };
}

/** Leave the add-member flow for the running console. */
export function finishAddMember(model: Model): Model {
  return model.snapshot ? hydrate(model.snapshot) : initialModel();
}

/** Enter the add-member flow at the explicit method choice. */
export function startAddMember(model: Model): Model {
  return {
    ...clearOneTime(model),
    screen: { kind: "add-member", step: "method" },
    addMemberMethod: null,
    reservationSelection: null,
    pairingPeer: null,
    receiptInput: "",
    inviteInput: "",
    replyInput: "",
    manualPeer: "",
    error: null,
    notice: null,
  };
}

/** Leave the add-member flow; any reservation is intentionally retained. */
export function cancelAddMember(model: Model): Model {
  if (!model.snapshot) {
    return initialModel();
  }
  return {
    ...hydrate(model.snapshot),
    notice: "已取消添加成员；预留保留，不会自动释放。",
  };
}

/** Record the explicit entry choice (no default). */
export function chooseAddMemberMethod(
  model: Model,
  method: AddMemberMethod,
): Model {
  return { ...model, addMemberMethod: method, error: null };
}

/** Continue from the method choice to the inviter or joiner flow. */
export function continueAddMember(model: Model): Model {
  if (model.addMemberMethod === "invite") {
    return { ...model, screen: { kind: "add-member", step: "reserve" } };
  }
  if (model.addMemberMethod === "paste_invite") {
    return { ...model, screen: { kind: "add-member", step: "paste-invite" } };
  }
  return model;
}

/** Explicit selection of an existing reservation; only a valid candidate. */
export function selectReservation(model: Model, assigned: string): Model {
  const row = reservationCandidates(model).find(
    (candidate) => candidate.assigned === assigned,
  );
  if (!row) {
    return model;
  }
  return {
    ...model,
    reservationSelection: { kind: "existing", assigned },
    error: null,
  };
}

/** Explicit "new reservation" choice (never a silent fallback). */
export function selectNewReservation(model: Model): Model {
  return { ...model, reservationSelection: { kind: "new" }, error: null };
}

/** Advance to the step that waits for an engine credential event. */
export function awaitCredential(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-credential" } };
}

/** The inviter chose to paste a receipt for an existing offered reservation. */
export function receiptStepForAddMember(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-receipt" } };
}

/** The inviter finished sending the `p2pjoin1:` credential. */
export function credentialSent(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-receipt" } };
}

/** The engine returned a one-time `p2pjoin1:` credential. */
export function enterJoinCredential(
  model: Model,
  assigned: string,
  credential: string,
): Model {
  if (model.screen.kind !== "add-member") {
    return model;
  }
  return {
    ...model,
    screen: { kind: "add-member", step: "join-credential" },
    pairingPeer: assigned,
    reservationSelection: { kind: "existing", assigned },
    oneTimeJoinCredential: credential,
  };
}

/** Wait for the engine to generate the connection INVITE. */
export function awaitInvite(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-invite" } };
}

/** The engine returned a one-time connection INVITE. */
export function enterConnectionInvite(
  model: Model,
  peer: string,
  invite: string,
): Model {
  if (model.screen.kind !== "add-member") {
    return model;
  }
  return {
    ...model,
    screen: { kind: "add-member", step: "invite" },
    pairingPeer: peer,
    oneTimeInvite: invite,
  };
}

/** The inviter sent the INVITE and is waiting for the joiner's REPLY. */
export function inviteSent(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-reply" } };
}

/** The joiner generated a one-time REPLY. */
export function enterReply(model: Model, peer: string, reply: string): Model {
  if (model.screen.kind !== "add-member") {
    return model;
  }
  return {
    ...model,
    screen: { kind: "add-member", step: "reply" },
    pairingPeer: peer,
    oneTimeReply: reply,
  };
}

/** The joiner sent the REPLY and waits without an application timeout. */
export function replySent(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-confirmation" } };
}

/** Open the advanced manual pairing escape hatch. */
export function openManualPairing(model: Model, peer = ""): Model {
  return {
    ...clearOneTime(model),
    screen: { kind: "add-member", step: "manual" },
    addMemberMethod: "invite",
    pairingPeer: peer || null,
    manualPeer: peer,
    error: null,
  };
}

/** Return from manual pairing to the method choice. */
export function backToMethod(model: Model): Model {
  return {
    ...clearOneTime(model),
    screen: { kind: "add-member", step: "method" },
    pairingPeer: null,
    error: null,
  };
}

/**
 * A one-time text can no longer be shown (gap, instance change, WebView
 * rebuild). Clear it and say so honestly; never fabricate recovery.
 */
export function markOneTimeLost(model: Model, reason: string): Model {
  const cleared = clearOneTime(model);
  if (model.screen.kind !== "add-member") {
    return cleared;
  }
  const step = model.screen.step;
  const hadOneTime = [
    "await-credential",
    "join-credential",
    "await-receipt",
    "await-invite",
    "invite",
    "await-reply",
    "reply",
    "await-confirmation",
  ].includes(step);
  if (!hadOneTime) {
    return cleared;
  }
  return {
    ...cleared,
    screen: { kind: "add-member", step: "lost" },
    lostReason: reason,
    lostFromStep: step,
  };
}

/** Whether the lost text can be regenerated without inventing a recovery. */
export function canRegenerateLostText(model: Model): boolean {
  return (
    model.pairingPeer !== null &&
    model.lostFromStep !== null &&
    [
      "await-invite",
      "invite",
      "await-reply",
      "reply",
      "await-confirmation",
    ].includes(model.lostFromStep)
  );
}

/** A pairing reached Connected: leave the wizard for the peer row. */
export function pairingConnected(model: Model, peer: string): Model {
  if (model.screen.kind !== "add-member" || model.pairingPeer !== peer) {
    return model;
  }
  if (!model.snapshot) {
    return model;
  }
  return {
    ...hydrate(model.snapshot),
    notice: `与 ${peer} 配对成功，已连接。`,
  };
}

/** Payload of `engine-event`. */
export interface EngineEventPayload {
  seq: string;
  event: unknown;
}

/**
 * Apply one sequenced engine event. Only pairing-relevant events change the
 * UI here; status-bearing events are refreshed through `refresh_engine_status`
 * by the shell (peer statistics never come from the event itself).
 */
export function applyEngineEvent(
  model: Model,
  payload: EngineEventPayload,
): Model {
  let next = setEngineEventSeq(model, payload.seq);
  const event = payload.event;
  if (!event || typeof event !== "object") {
    return next;
  }
  const record = event as Record<string, unknown>;
  if ("JoinCredential" in record) {
    const credential = record.JoinCredential as {
      assigned?: unknown;
      credential?: unknown;
    };
    if (
      next.screen.kind === "add-member" &&
      next.addMemberMethod === "invite" &&
      typeof credential.assigned === "string" &&
      typeof credential.credential === "string"
    ) {
      next = enterJoinCredential(
        next,
        credential.assigned,
        credential.credential,
      );
    }
  }
  if ("PairingPrompt" in record) {
    const prompt = record.PairingPrompt as {
      kind?: unknown;
      peer?: unknown;
      text?: unknown;
    };
    if (
      next.screen.kind === "add-member" &&
      typeof prompt.peer === "string" &&
      typeof prompt.text === "string"
    ) {
      if (prompt.kind === "invite") {
        next = enterConnectionInvite(next, prompt.peer, prompt.text);
      } else if (prompt.kind === "reply") {
        next = enterReply(next, prompt.peer, prompt.text);
      }
      // `comparison_code` is auto-confirmed and never shown.
    }
  }
  if ("PeerState" in record) {
    const state = record.PeerState as { peer?: unknown; state?: unknown };
    if (typeof state.peer === "string" && state.state === "connected") {
      next = pairingConnected(next, state.peer);
    }
  }
  return next;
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

export function setReceiptInput(model: Model, value: string): Model {
  return { ...model, receiptInput: value };
}

export function setInviteInput(model: Model, value: string): Model {
  return { ...model, inviteInput: value };
}

export function setReplyInput(model: Model, value: string): Model {
  return { ...model, replyInput: value };
}

export function setManualPeer(model: Model, value: string): Model {
  return { ...model, manualPeer: value };
}

export function setNotice(model: Model, notice: string | null): Model {
  return { ...model, notice };
}

export function setDisconnectConfirmPeer(
  model: Model,
  peer: string | null,
): Model {
  return { ...model, disconnectConfirmPeer: peer };
}

export function setDisconnectAllConfirm(model: Model, open: boolean): Model {
  return { ...model, disconnectAllConfirm: open };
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

function base64BodyIssue(text: string, prefix: string, label: string): string | null {
  if (text === "") {
    return `请粘贴以 ${prefix} 开头的${label}`;
  }
  if (!text.startsWith(prefix)) {
    return `${label}必须以 ${prefix} 开头`;
  }
  const body = text.slice(prefix.length).replace(/=+$/, "");
  if (body === "") {
    return `${label}格式不完整`;
  }
  if (!/^[A-Za-z0-9+/_-]+$/.test(body)) {
    return `${label}包含无效字符`;
  }
  return null;
}

/** `p2pack1:` receipt pasted by the inviter. */
export function receiptIssue(value: string): string | null {
  return base64BodyIssue(value.trim(), "p2pack1:", "回执");
}

/** Connection-stage `p2pnet1:` INVITE or REPLY. */
export function connectionInviteIssue(value: string): string | null {
  return base64BodyIssue(value.trim(), "p2pnet1:", "连接邀请文本");
}

/** Manual pairing address must be a 10.77.0.x host address. */
export function peerAddressIssue(value: string): string | null {
  const text = value.trim();
  if (text === "") {
    return "请输入成员地址";
  }
  if (!/^10\.77\.0\.(?:[1-9]|[1-9]\d|1\d\d|2[0-4]\d|25[0-4])$/.test(text)) {
    return "请输入 10.77.0.2–10.77.0.254 之间的地址";
  }
  return null;
}

/** Human label for one peer sub-state. */
export function peerStateLabel(state: SessionState): string {
  switch (state) {
    case "idle":
      return "未连接";
    case "pairing":
      return "配对中";
    case "connecting":
      return "连接中";
    case "connected":
      return "已连接";
    case "reconnecting":
      return "重连中";
    case "failed":
      return "失败";
    case "closed":
      return "对端已离开";
  }
}

/** Running-console title derived from the session overview. */
export function overviewText(status: EngineStatusSummary): string {
  switch (status.overview) {
    case "no_members":
      return "运行中 · 无成员";
    case "connecting":
      return "运行中 · 正在配对/连接";
    case "connected":
      return `运行中 · 已连接 ${status.peer_connected}/${status.peer_total}`;
    case "partial_reconnect":
      return `运行中 · 已连接 ${status.peer_connected}/${status.peer_total}（部分成员重连/失败）`;
    case "reconnecting":
      return "运行中 · 成员重连中";
    case "members_failed":
      return "运行中 · 成员失败/离线";
  }
}

function addMemberPrimary(model: Model): Action {
  const step = model.screen.kind === "add-member" ? model.screen.step : "method";
  const busyReason = model.busy ? "正在处理" : null;
  switch (step) {
    case "method": {
      const chosen = model.addMemberMethod !== null;
      return action(
        "add-member-continue",
        "继续",
        chosen && !model.busy,
        chosen
          ? busyReason
          : "请先显式选择邀请新成员或粘贴连接邀请（没有默认选项）",
      );
    }
    case "reserve": {
      if (!model.reservationSelection) {
        return action(
          "none",
          "继续",
          false,
          "请显式选择一条预留或新建预留（只有一条也要点选）",
        );
      }
      if (model.reservationSelection.kind === "new") {
        return action(
          "reserve-new",
          "新建预留（分配新地址）",
          !model.busy,
          busyReason,
        );
      }
      const row = selectedReservation(model);
      if (!row) {
        return action("none", "继续", false, "所选预留已释放或不可用");
      }
      if (row.state === "acknowledged") {
        return action(
          "create-connection-invite",
          "生成连接邀请",
          !model.busy,
          busyReason,
        );
      }
      return action("paste-receipt", "粘贴对方回执", !model.busy, busyReason);
    }
    case "await-credential":
      return action("none", "等待引擎生成凭证…", false, "请稍候");
    case "join-credential":
      return action(
        "credential-sent",
        "我已发送凭证，等待回执",
        !model.busy,
        busyReason,
      );
    case "await-receipt": {
      const issue = receiptIssue(model.receiptInput);
      return action(
        "ack-receipt",
        "确认回执",
        issue === null && !model.busy,
        issue ?? busyReason,
      );
    }
    case "await-invite":
      return action("none", "正在生成连接邀请…", false, "请稍候");
    case "invite":
      return action(
        "invite-sent",
        "我已发送邀请，等待 REPLY",
        !model.busy,
        busyReason,
      );
    case "await-reply": {
      const issue = connectionInviteIssue(model.replyInput);
      return action(
        "submit-reply",
        "提交 REPLY",
        issue === null && !model.busy,
        issue ?? busyReason,
      );
    }
    case "paste-invite": {
      const issue = connectionInviteIssue(model.inviteInput);
      return action(
        "generate-reply",
        "生成 REPLY",
        issue === null && !model.busy,
        issue ?? busyReason,
      );
    }
    case "reply":
      return action(
        "reply-sent",
        "我已发送 REPLY，等待确认",
        !model.busy,
        busyReason,
      );
    case "await-confirmation":
      return action("none", "等待对方确认…", false, "无应用层超时；可取消");
    case "manual": {
      const issue = peerAddressIssue(model.manualPeer);
      return action(
        "create-manual-invite",
        "生成连接邀请",
        issue === null && !model.busy,
        issue ?? busyReason,
      );
    }
    case "lost":
      return action("finish-add-member", "返回主控台", !model.busy, busyReason);
  }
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
        !model.busy,
        model.busy ? "正在处理" : null,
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
      switch (model.screen.step) {        case "role": {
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
    case "add-member":
      return addMemberPrimary(model);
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
    case "running": {
      const active = peerRows(model).some((row) =>
        ["connecting", "connected", "reconnecting", "failed"].includes(
          row.state,
        ),
      );
      return [
        action(
          "disconnect-all",
          "断开全部",
          active && !model.busy,
          active ? (model.busy ? "正在处理" : null) : "没有活动会话",
        ),
        action("stop-network", "停止网络", !model.busy, model.busy ? "正在停止" : null),
        action("toggle-diagnostics", "诊断", true, null),
      ];
    }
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
    case "add-member": {
      const step = model.screen.step;
      const cancel = action(
        "cancel-add-member",
        step === "await-confirmation" ? "取消等待" : "取消",
        enabled,
        null,
      );
      if (step === "lost") {
        const canRegenerate = canRegenerateLostText(model);
        return [
          action(
            "regenerate-invite",
            "重新生成连接邀请",
            canRegenerate && enabled,
            canRegenerate
              ? null
              : "原一次性文本已丢失；凭据无法恢复，请返回主控台重新开始",
          ),
          cancel,
        ];
      }
      if (step === "manual") {
        return [action("back-to-method", "返回上一步", enabled, null), cancel];
      }
      return [cancel];
    }
    case "edit":
      return [action("cancel-edit", "取消", enabled, null)];
    case "delete":
      return [action("cancel-delete", "取消", enabled, null)];
  }
}

/** Whether closing the window would discard unsubmitted wizard input. */
export function wizardDirty(model: Model): boolean {
  if (model.screen.kind === "add-member") {
    return (
      model.addMemberMethod !== null ||
      model.oneTimeJoinCredential !== null ||
      model.oneTimeInvite !== null ||
      model.oneTimeReply !== null ||
      model.receiptInput.trim() !== "" ||
      model.inviteInput.trim() !== "" ||
      model.replyInput.trim() !== "" ||
      model.manualPeer.trim() !== ""
    );
  }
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

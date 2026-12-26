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
  drop_unknown_address: number | string;
  drop_peer_offline: number | string;
  drop_invalid: number | string;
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
  sent_packets: number | string;
  received_packets: number | string;
  sent_bytes: number | string;
  received_bytes: number | string;
  drop_total: number | string;
  effective_mtu: number;
  last_failure: UiError | null;
  remote_left: string | null;
  unpersisted: boolean;
  actions: PeerActionId[];
}

/** One engine-reported reservation (inviter selection). */
export interface ReservationRow {
  epoch?: string;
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
  exit_code: number | null;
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
    exit_code: null,
    stop_timeout: false,
    status: null,
  };
}

export interface UiError {
  check?: { peer: string | null };
  code: string;
  category: string;
  message_zh: string;
  detail?: string | null;
}

export interface ConfigSummary {
  network_name: string;
  virtual_ip: string;
  role: "creator" | "joiner" | "legacy";
  peer_count: number;
  mtu: number;
  tun_name: string;
  peers: PeerSummary[];
}

export interface PeerSummary {
  ip: string;
  label: string | null;
}

/** Version-2 network identity (ticket 14): stable ids plus editable names. */
export interface NetworkIdentitySummary {
  id: string;
  name: string;
  creator_id: string;
  creator_device: string;
}

export interface JoinPreview {
  inviter: string;
  assigned: string;
}

export interface AppSnapshot {
  personal_note?: string;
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
  /** Owner reservations loaded from disk while the engine is stopped. */
  offline_reservations: ReservationRow[];
  /** Corrupt/unreadable reservations.toml; fail closed. */
  reservations_error: UiError | null;
  /** Version-2 network identities; fail closed via `networks_error`. */
  networks?: NetworkIdentitySummary[];
  networks_error?: UiError | null;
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
  local_reservations: ReservationRow[];
  reservations_error: UiError | null;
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
  | { kind: "recovering" }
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
  | "review-receipt"
  | "await-invite"
  | "invite"
  | "await-reply"
  | "paste-invite"
  | "reply"
  | "await-confirmation"
  | "manual"
  | "lost";

/** Explicit add-member entry choice; `null` until the user picks one. */
export type AddMemberMethod = "invite" | "paste_invite" | "connect";

/** Explicit reservation choice; never defaulted. */
export type ReservationSelection =
  | { kind: "existing"; assigned: string }
  | { kind: "new" }
  | null;

/** Close-confirmation variants the backend can request. */
export type CloseKind = "wizard" | "engine" | "engine_error";

/**
 * Correct recovery for a lost one-time text (SPEC §18.7.5/§18.7.8).
 * The action is chosen by pairing type, never invented.
 */
export type LostRecovery =
  | "regenerate_invite"
  | "re_paste_invite"
  | "cancel_reservation_reinvite"
  | "re_paste_receipt";

export interface Action {
  id: string;
  label: string;
  enabled: boolean;
  reason: string | null;
}

interface PausedExchange {
  crossedReply: boolean;
  step: "invite" | "reply" | "await-confirmation";
  addMemberMethod: AddMemberMethod | null;
  connectionInput: string;
  oneTimeInvite: string | null;
  oneTimeReply: string | null;
}

export interface Model {
  snapshot: AppSnapshot | null;
  screen: Screen;
  loading: boolean;
  busy: boolean;
  pendingPairing?: symbol;
  error: UiError | null;
  dataDirInput: string;
  dataDirError: UiError | null;
  role: Role | null;
  networkName: string;
  creatorIp: string;
  personalNote: string;
  memberNotes?: Record<string, string>;
  localDisplayName: string;
  /**
   * Version-2 network identity editor (ticket 14): the selected record's id
   * plus its editable network and creator device names. `identityId` is
   * `null` when no record is selected or none exists.
   */
  identityId: string | null;
  identityNetworkName: string;
  identityDeviceName: string;
  credential: string;
  preview: JoinPreview | null;
  receipt: string | null;
  successToken?: symbol;
  inviteAfterStart?: boolean;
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
  /** Pending auto-copy of a freshly generated INVITE (consumed by the UI). */
  inviteAutoCopy: string | null;
  /** Address the current pairing belongs to. */
  pairingPeer: string | null;
  lastDeliveredSeq: string | null;
  /** Why a one-time text can no longer be shown, if it was lost. */
  lostReason: string | null;
  /** Step whose one-time text was lost; controls honest recovery actions. */
  lostFromStep: AddMemberStep | null;
  /** Correct recovery action for the lost text. */
  lostRecovery: LostRecovery | null;
  /** Diagnostics: confirm deleting a leftover reservations.toml. */
  clearReservationsConfirm: boolean;
  /** Inputs typed into the add-member flow. */
  receiptInput: string;
  reviews: Record<string, string>;
  revocations: ReservationRow[];
  revocationResults: string[];
  requestedIp: string;
  connectionInput: string;
  pendingJoin?: { peer: string; reply?: string };
  crossedReply: boolean;
  paused: Record<string, PausedExchange>;
  manualPeer: string;
  /** Non-error notice (cancelled pairing, connected, lost text). */
  notice: string | null;
  /** Row-level disconnect confirmation target. */
  disconnectConfirmPeer: string | null;
  /** "Disconnect all" confirmation. */
  disconnectAllConfirm: boolean;
}

const DEFAULT_NETWORK_NAME = "我的网络";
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
    creatorIp: "",
    personalNote: "",
    localDisplayName: "",
    identityId: null,
    identityNetworkName: "",
    identityDeviceName: "",
    credential: "",
    preview: null,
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
    inviteAutoCopy: null,
    crossedReply: false,
    pairingPeer: null,
    lastDeliveredSeq: null,
    lostReason: null,
    lostFromStep: null,
    lostRecovery: null,
    receiptInput: "",
    reviews: {},
    revocations: [],
    revocationResults: [],
    requestedIp: "",
    connectionInput: "",
    paused: {},
    manualPeer: "",
    notice: null,
    disconnectConfirmPeer: null,
    disconnectAllConfirm: false,
    clearReservationsConfirm: false,
  };
}

/** Rebuild state from a backend snapshot. One-time receipts are dropped. */
export function hydrate(snapshot: AppSnapshot): Model {
  return {
    ...initialModel(),
    snapshot,
    lastDeliveredSeq: snapshot.engine.event_seq,
    loading: false,
    screen: screenForSnapshot(snapshot),
    dataDirInput: snapshot.data_dir ?? snapshot.default_data_dir,
    dataDirError: snapshot.data_dir_error,
    localDisplayName: snapshot.local_display_name ?? "",
  };
}

/** Version-2 network identities from a snapshot; empty when absent or unready. */
export function networkIdentities(snapshot: AppSnapshot | null): NetworkIdentitySummary[] {
  return snapshot?.networks ?? [];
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
  const current = model.snapshot.engine;
  if (current.instance_id === engine.instance_id && current.phase === engine.phase &&
      current.event_seq && engine.event_seq && BigInt(current.event_seq) > BigInt(engine.event_seq)) {
    return model;
  }
  const snapshot = { ...model.snapshot, engine };
  if ((engine.phase === "engine_error" && current.phase !== "engine_error") ||
      (engine.phase === "running" && current.instance_id && engine.instance_id &&
        current.instance_id !== engine.instance_id)) {
    return {
      ...finishAddMember(model, snapshot),
      diagnosticsOpen: model.diagnosticsOpen,
      diagnostics: updatedDiagnostics(model.diagnostics, engine),
    };
  }
  const engineOwned = [
    "configured",
    "starting",
    "running",
    "stopping",
    "needs-admin",
    "engine-error",
  ].includes(model.screen.kind);
  const next: Model = {
    ...model,
    snapshot,
    paused: activeExchanges(model, engine),
    disconnectConfirmPeer: engine.phase === "running" && engine.status?.peers.some(row =>
      row.ip === model.disconnectConfirmPeer && row.actions.includes("disconnect")) ? model.disconnectConfirmPeer : null,
    error: model.error?.check && engine.phase !== "running" ? null : model.error,
    diagnostics: updatedDiagnostics(model.diagnostics, engine),
    lastDeliveredSeq: engine.instance_id === model.snapshot.engine.instance_id
      ? model.lastDeliveredSeq : engine.event_seq,
    screen: engineOwned ? screenForSnapshot(snapshot) : model.screen,
  };
  if (!model.inviteAfterStart || next.screen.kind === "starting") return next;
  next.inviteAfterStart = false;
  return next.screen.kind === "running"
    ? continueAddMember(chooseAddMemberMethod(startAddMember(next), "invite")) : next;
}

export function beginSavedInvite(model: Model): Model {
  if (!model.snapshot || model.screen.kind !== "wizard" || model.screen.step !== "receipt") return model;
  return { ...finishReceipt(model, model.snapshot), inviteAfterStart: true };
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
    paused: activeExchanges(model, snapshot.engine),
    diagnostics: updatedDiagnostics(model.diagnostics, snapshot.engine),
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

/** Whether the engine is running and can accept commands. */
export function engineRunning(model: Model): boolean {
  return model.snapshot?.engine.phase === "running";
}

export function offlineReserveAvailable(model: Model): boolean {
  return offlineReserveReason(model) === null;
}

/** Why the offline action is unavailable, for the configured console. */
export function offlineReserveReason(model: Model): string | null {
  if (model.snapshot?.reservations_error) {
    return "预留文件无法读取，请先修复或清理";
  }
  const config = model.snapshot?.config;
  if (!config || (config.role !== "creator" && config.role !== "legacy")) {
    return "加入设备需要先启动网络并同步成员信息";
  }
  if (config.peer_count > 0) {
    return "已有成员，预留需要引擎运行";
  }
  if (model.snapshot?.engine.phase !== "stopped") {
    return "引擎未停止，不能离线写入预留";
  }
  return null;
}

function reservationRange(model: Model) {
  const config = model.snapshot?.config;
  const peers = peerRows(model);
  const hasMembers = Boolean(config?.peer_count || peers.length);
  const initial = config?.role === "creator" && !hasMembers;
  const rows = engineStatus(model)?.reservations ?? model.snapshot?.offline_reservations ?? [];
  const occupied = new Set([
    config?.virtual_ip,
    ...(config?.peers ?? []).map(peer => peer.ip),
    ...peers.map(peer => peer.ip),
    ...rows.filter(row => row.state !== "released" || !row.persisted ||
      (hasMembers && row.owner && row.pending_broadcast)).map(row => row.assigned),
  ]);
  return { first: initial ? 1 : 2, occupied };
}

export function reservationPreview(model: Model): string | null {
  if (!engineRunning(model) && !offlineReserveAvailable(model)) return null;
  const { first, occupied } = reservationRange(model);
  for (let host = first; host <= 254; host++) {
    const ip = `10.77.0.${host}`;
    if (!occupied.has(ip)) return ip;
  }
  return null;
}

/** Active local owner reservations usable by the inviter step. */
export function reservationCandidates(model: Model): ReservationRow[] {
  const status = engineStatus(model);
  const rows = status
    ? status.reservations
    : (model.snapshot?.offline_reservations ?? []);
  return rows.filter((row) => row.owner && row.state !== "released");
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
    crossedReply: false,
    oneTimeJoinCredential: null,
    oneTimeInvite: null,
    oneTimeReply: null,
    inviteAutoCopy: null,
    lostReason: null,
    lostFromStep: null,
    lostRecovery: null,
  };
}

/** Leave the add-member flow for the running console. */
export function finishAddMember(model: Model, snapshot = model.snapshot): Model {
  if (!snapshot) return initialModel();
  const next = hydrate(snapshot);
  if (snapshot.config && snapshot.data_dir === model.snapshot?.data_dir &&
      snapshot.config.virtual_ip === model.snapshot.config?.virtual_ip) {
    next.reviews = model.reviews;
    next.receipt = model.receipt;
    if (snapshot.engine.phase === "running" && snapshot.engine.instance_id === model.snapshot.engine.instance_id) {
      next.paused = model.paused;
    }
  }
  return next;
}

function activeExchanges(model: Model, engine: EngineView): Model["paused"] {
  if (engine.phase !== "running" || engine.instance_id !== model.snapshot?.engine.instance_id) return {};
  if (!engine.status) return model.paused;
  return Object.fromEntries(Object.entries(model.paused).filter(([peer]) =>
    engine.status?.peers.some(row => row.ip === peer && ["pairing", "connecting"].includes(row.state)) ||
    engine.status?.reservations.some(row => row.assigned === peer && ["pairing", "connecting"].includes(row.session))));
}

export function forgetExchange(model: Model, peer: string): Model {
  if (!model.paused[peer]) return model;
  const paused = { ...model.paused };
  delete paused[peer];
  return { ...model, paused };
}

export function pauseExchange(model: Model): Model {
  const { screen, pairingPeer, connectionInput, oneTimeInvite, oneTimeReply, addMemberMethod } = model;
  const next = finishAddMember(model);
  if (pairingPeer && screen.kind === "add-member" && engineRunning(model) &&
      (screen.step === "invite" || screen.step === "reply" || screen.step === "await-confirmation")) {
    next.paused = { ...next.paused, [pairingPeer]: { step: screen.step, crossedReply: model.crossedReply,
      connectionInput, oneTimeInvite, oneTimeReply, addMemberMethod } };
  }
  return next;
}

export function resumeExchange(model: Model, peer: string): Model {
  const saved = model.paused[peer];
  if (!saved || !engineRunning(model) || model.busy || model.screen.kind !== "add-member" ||
      model.screen.step !== "paste-invite") return model;
  const { step, ...fields } = saved;
  return { ...forgetExchange(model, peer), ...fields, pairingPeer: peer, screen: { kind: "add-member", step } };
}

export function invitationManager(model: Model): Model {
  const fresh = startAddMember({ ...model, revocations: [], revocationResults: [] });
  return continueAddMember(chooseAddMemberMethod(fresh, "invite"));
}

export function invitationKey(row: ReservationRow): string {
  return `${row.inviter}/${row.assigned}/${row.epoch}`;
}

export function prepareRevocations(model: Model, peers: string[]): Model {
  const revocations = reservationCandidates(model).filter(row => row.epoch && peers.includes(row.assigned));
  return { ...invitationManager(model), revocations };
}

export async function confirmRevocations(
  read: () => Model,
  write: (next: Model) => void,
  revoke: (peer: string, epoch: string) => Promise<{ view: EngineView; error: UiError | null }>,
): Promise<void> {
  const targets = read().revocations;
  const instance = read().snapshot?.engine.instance_id;
  const results: string[] = [];
  for (const target of targets) {
    const peer = target.assigned;
    if (!target.epoch || !instance || read().snapshot?.engine.instance_id !== instance ||
        !reservationCandidates(read()).some(row => invitationKey(row) === invitationKey(target))) {
      results.push(`${peer}：邀请已变化，请重新核对`);
      continue;
    }
    try {
      const response = await revoke(peer, target.epoch);
      if (response.view.instance_id !== instance || read().snapshot?.engine.instance_id !== instance) {
        results.push(`${peer}：结果未明，请刷新核对`);
        continue;
      }
      const next = applyEngineView(read(), response.view);
      const reviews = { ...next.reviews };
      if (!response.error) delete reviews[invitationKey(target)];
      write({ ...next, reviews });
      results.push(`${peer}：${response.error?.message_zh ?? "本机已撤销"}`);
    } catch {
      results.push(`${peer}：结果未明，请刷新核对`);
    }
  }
  write({ ...read(), revocations: [], revocationResults: results });
}

export async function processReceipt(
  read: () => Model,
  write: (next: Model) => void,
  backend: Pick<typeof import("./api").api, "reviewMemberReceipt" | "ackMemberReceipt">,
): Promise<void> {
  const current = read();
  const row = selectedReservation(current);
  const text = current.receiptInput.trim();
  const action = primaryAction(current);
  if (!row || !action.enabled || action.id !== "review-receipt") return;
  const peer = row.assigned;
  const key = invitationKey(row);
  write(setBusy(setError(current, null), true));
  try {
    const state = await backend.reviewMemberReceipt(text, peer);
    const latest = read();
    const selected = selectedReservation(latest);
    if (!selected || invitationKey(selected) !== key || latest.receiptInput.trim() !== text) return;
    if (state === "acknowledged" && latest.snapshot) {
      const reconcile = (rows: ReservationRow[]) => rows.map<ReservationRow>(item =>
        item.owner && item.assigned === peer && item.state === "offered"
          ? { ...item, state: "acknowledged" } : item);
      const status = engineStatus(latest);
      write(status ? applyEngineView(latest, { ...latest.snapshot.engine,
        status: { ...status, reservations: reconcile(status.reservations) } })
        : applySnapshot(latest, { ...latest.snapshot,
          offline_reservations: reconcile(latest.snapshot.offline_reservations) }));
    } else if (state === "offered") {
      const response = await backend.ackMemberReceipt(text, peer);
      if (response.error) {
        write(setError(read(), response.error));
        return;
      }
      if (response.snapshot) write(applySnapshot(read(), response.snapshot));
      else if (read().snapshot?.engine.instance_id === response.view.instance_id) {
        write(applyEngineView(read(), response.view));
      }
    }
    const updated = read();
    if (selectedReservation(updated)?.assigned !== peer || selectedReservation(updated)?.state !== "acknowledged") {
      throw Error("请刷新邀请管理，核实回执接收结果");
    }
    const reviews = { ...updated.reviews };
    delete reviews[key];
    write(selectReservation({ ...updated, reviews }, peer));
  } finally {
    write(setBusy(read(), false));
  }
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
    connectionInput: "",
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
  return withSuccess(finishAddMember(model), model.addMemberMethod === "connect"
      ? `已取消与 ${model.pairingPeer} 的本次连接，成员和地址已保留。`
      : "已取消添加成员；预留保留，不会自动释放。");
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
  const receiptInput = row.state === "offered" ? model.reviews[invitationKey(row)] ?? "" : "";
  return {
    ...model,
    screen: { kind: "add-member", step: receiptInput ? "review-receipt" : "reserve" },
    receiptInput,
    pairingPeer: assigned,
    reservationSelection: { kind: "existing", assigned },
    error: null,
  };
}

/** Explicit "new reservation" choice (never a silent fallback). */
export function selectNewReservation(model: Model): Model {
  return { ...model, pairingPeer: null, requestedIp: "", reservationSelection: { kind: "new" }, error: null };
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
export function awaitInvite(model: Model, peer = model.pairingPeer): Model {
  return { ...model, pairingPeer: peer, screen: { kind: "add-member", step: "await-invite" } };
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
    inviteAutoCopy: invite,
  };
}

/** The UI attempted the INVITE clipboard write; drop the pending intent. */
export function clearInviteAutoCopy(model: Model): Model {
  if (model.inviteAutoCopy === null) {
    return model;
  }
  return { ...model, inviteAutoCopy: null };
}

/** The inviter sent the INVITE and is waiting for the joiner's REPLY. */
export function inviteSent(model: Model): Model {
  return { ...model, screen: { kind: "add-member", step: "await-reply" } };
}

/** The joiner generated a one-time REPLY. */
export function enterReply(model: Model, peer: string, reply: string | null, crossedReply = false): Model {
  if (model.screen.kind !== "add-member") {
    return model;
  }
  return {
    ...model,
    screen: { kind: "add-member", step: "reply" },
    crossedReply,
    addMemberMethod: "paste_invite",
    pairingPeer: peer,
    oneTimeInvite: null,
    connectionInput: "",
    pendingJoin: undefined,
    oneTimeReply: reply,
  };
}

/** The joiner sent the REPLY and waits without an application timeout. */
export function replySent(model: Model): Model {
  return { ...model, crossedReply: false, oneTimeReply: null, screen: { kind: "add-member", step: "await-confirmation" } };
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
 *
 * The correct recovery action is inferred from the pairing step/type, or
 * supplied explicitly when a reload only leaves a `pairing/connecting` peer
 * and persisted reservation behind.
 */
export function markOneTimeLost(
  model: Model,
  reason: string,
  recoveryOverride: LostRecovery | null = null,
  force = false,
): Model {
  const cleared = clearOneTime({ ...model, paused: {}, pendingJoin: undefined, pendingPairing: undefined,
    busy: model.pendingPairing ? false : model.busy });
  const step = model.screen.kind === "add-member" ? model.screen.step : null;
  if (!force && step === null) {
    return cleared;
  }
  const hadOneTime =
    step === null ||
    [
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
    lostRecovery:
      recoveryOverride ?? inferLostRecovery(model, step, model.addMemberMethod),
    receiptInput: "",
    connectionInput: "",
    pendingJoin: undefined,
    manualPeer: "",
  };
}

function inferLostRecovery(
  model: Model,
  step: AddMemberStep | null,
  method: AddMemberMethod | null,
): LostRecovery | null {
  switch (step) {
    case "await-credential":
    case "join-credential":
      return "cancel_reservation_reinvite";
    case "await-invite":
    case "invite":
    case "await-reply":
      return "regenerate_invite";
    case "await-receipt":
      return "re_paste_receipt";
    case "reply":
    case "await-confirmation":
      return method === "paste_invite" ? "re_paste_invite" : "regenerate_invite";
    case "lost":
      return model.lostRecovery;
    default:
      return null;
  }
}

/** Address a lost-text recovery action applies to, without guessing between
 * multiple candidates. */
export function recoveryPeer(model: Model): string | null {
  if (model.pairingPeer) {
    return model.pairingPeer;
  }
  if (model.reservationSelection?.kind === "existing") {
    return model.reservationSelection.assigned;
  }
  const candidates = reservationCandidates(model);
  return candidates.length === 1 ? candidates[0]!.assigned : null;
}

/** The single correct action offered for a lost one-time text. */
export function lostRecoveryAction(model: Model): Action | null {
  const recovery = model.lostRecovery;
  if (!recovery) {
    return null;
  }
  const running = engineRunning(model);
  const peer = recoveryPeer(model);
  const engineReason = running ? null : "需要引擎运行才能继续配对";
  switch (recovery) {
    case "regenerate_invite":
      return action(
        "regenerate-invite",
        "重新生成连接邀请",
        running && peer !== null && !model.busy,
        peer === null
          ? "找不到当前配对的成员地址"
          : engineReason ?? (model.busy ? "正在处理" : null),
      );
    case "re_paste_invite":
      return action(
        "re-paste-invite",
        "重新粘贴连接邀请",
        !model.busy,
        model.busy ? "正在处理" : null,
      );
    case "cancel_reservation_reinvite":
      return action(
        "cancel-reservation-reinvite",
        "核对要撤销的邀请",
        running && peer !== null && !model.busy,
        peer === null
          ? "找不到要取消的预留地址"
          : engineReason ?? (model.busy ? "正在处理" : null),
      );
    case "re_paste_receipt":
      return action(
        "re-paste-receipt",
        "重新粘贴凭证",
        !model.busy,
        model.busy ? "正在处理" : null,
      );
  }
}

/** Enter the explicit recovery screen; every operation is disabled there. */
export function beginRecovery(model: Model): Model {
  return { ...model, screen: { kind: "recovering" } };
}

/** Leave recovery for the screen implied by the reconciled snapshot. */
export function finishRecovery(model: Model): Model {
  if (!model.snapshot) {
    return model;
  }
  return { ...model, screen: screenForSnapshot(model.snapshot) };
}

/**
 * Reconcile a rebuilt WebView from the snapshot alone: engine/peer/reservation
 * state comes back, one-time texts do not. A `pairing/connecting` peer with no
 * persisted owner reservation means the joiner lost its REPLY; an `offered`
 * owner reservation means the `p2pjoin1:` credential is gone; an
 * `acknowledged` owner reservation means the connection INVITE is gone.
 */
export function recoverAfterReload(model: Model, reason: string): Model {
  if (!model.snapshot) {
    return model;
  }
  const peers = model.snapshot.engine.status?.peers ?? [];
  const active = peers.filter(
    (row) => row.state === "pairing" || row.state === "connecting",
  );
  if (active.length !== 1) {
    return model;
  }
  const [pairing] = active;
  const rows = reservationCandidates(model);
  const owner = rows.find((row) => row.assigned === pairing.ip);
  let recovery: LostRecovery;
  if (!owner) {
    recovery = "re_paste_invite";
  } else if (owner.state === "offered") {
    recovery = "cancel_reservation_reinvite";
  } else {
    recovery = "regenerate_invite";
  }
  return {
    ...markOneTimeLost(model, reason, recovery, true),
    pairingPeer: pairing.ip,
    addMemberMethod: recovery === "re_paste_invite" ? "paste_invite" : "invite",
  };
}

/** A pairing reached Connected: leave the wizard for the peer row. */
export function pairingConnected(model: Model, peer: string): Model {
  if (model.screen.kind !== "add-member" || model.pairingPeer !== peer) {
    return model;
  }
  if (!model.snapshot) {
    return model;
  }
  return withSuccess(finishAddMember(model), `与 ${peer} 配对成功，已连接。`);
}

/** Payload of `engine-event`. */
export interface EngineEventPayload {
  instance_id?: string;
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
  const engine = model.snapshot?.engine;
  if ((payload.instance_id !== undefined && payload.instance_id !== engine?.instance_id) ||
      (model.lastDeliveredSeq && BigInt(payload.seq) <= BigInt(model.lastDeliveredSeq))) {
    return model;
  }
  let next: Model = { ...model, lastDeliveredSeq: payload.seq };
  if (!engine?.event_seq || BigInt(payload.seq) > BigInt(engine.event_seq)) {
    next = setEngineEventSeq(next, payload.seq);
  }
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
      next.screen.step === "await-credential" &&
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
    if (prompt.kind === "reply" && typeof prompt.peer === "string" && typeof prompt.text === "string") {
      const saved = next.paused[prompt.peer];
      if (saved?.step === "reply" && !saved.oneTimeReply) {
        next.paused = { ...next.paused, [prompt.peer]: { ...saved, oneTimeReply: prompt.text } };
      }
    }
    if (
      next.screen.kind === "add-member" &&
      !["reserve", "await-receipt", "review-receipt", "join-credential"].includes(next.screen.step) &&
      (!next.pairingPeer || next.pairingPeer === prompt.peer) &&
      typeof prompt.peer === "string" &&
      typeof prompt.text === "string"
    ) {
      if (prompt.kind === "invite" && ["await-invite", "invite"].includes(next.screen.step)) {
        // A freshly generated (or refreshed) INVITE is shown and auto-copied
        // in both the waiting and already-showing states; stale prompts in
        // reply/other steps stay ignored (ticket 41).
        next = enterConnectionInvite(next, prompt.peer, prompt.text);
      } else if (prompt.kind === "reply" && next.pendingJoin?.peer === prompt.peer && !next.pendingJoin.reply) {
        next.pendingJoin = { peer: prompt.peer, reply: prompt.text };
      } else if (prompt.kind === "reply" && next.screen.step === "reply" && !next.oneTimeReply) {
        next.oneTimeReply = prompt.text;
      }
      // `comparison_code` is auto-confirmed and never shown.
    }
  }
  if ("PeerState" in record) {
    const state = record.PeerState as { peer?: unknown; state?: unknown };
    if (typeof state.peer === "string" && ["connected", "failed", "idle"].includes(String(state.state))) {
      next = forgetExchange(next, state.peer);
    }
    if (typeof state.peer === "string" && state.state === "connected") {
      next = pairingConnected(next, state.peer);
    } else if (state.state === "failed" && state.peer === next.pairingPeer &&
        next.screen.kind === "add-member" &&
        (next.addMemberMethod === "connect" ||
          ["invite", "await-reply", "reply", "await-confirmation"].includes(next.screen.step))) {
      const message = next.addMemberMethod === "connect"
        ? `与 ${state.peer} 连接失败，成员和地址已保留，可在成员行重试。`
        : `与 ${state.peer} 连接失败，可重新配对。`;
      next = setNotice(finishAddMember(next), message);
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
  return { ...model, credential: value, preview: null, error: null };
}

export function acceptPreview(model: Model, text: string, preview: JoinPreview): Model {
  if (model.screen.kind !== "wizard" || model.screen.step !== "join" || model.credential !== text) return model;
  return { ...model, preview };
}

export function setReceiptInput(model: Model, value: string): Model {
  const row = selectedReservation(model);
  const reviews = { ...model.reviews };
  if (row?.state === "offered") reviews[invitationKey(row)] = value.trim();
  return { ...model, receiptInput: value, reviews, error: null };
}

export function setManualPeer(model: Model, value: string): Model {
  return { ...model, manualPeer: value };
}

export function setNotice(model: Model, notice: string | null): Model {
  return { ...model, notice, successToken: undefined };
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

/** Diagnostics "clean leftover reservations" second confirmation. */
export function setClearReservationsConfirm(model: Model, open: boolean): Model {
  return { ...model, clearReservationsConfirm: open };
}

/** Leave the lost screen for a user-chosen recovery navigation step. */
export function clearLostState(model: Model): Model {
  return { ...model, lostReason: null, lostFromStep: null, lostRecovery: null };
}

/** Enter the one-time receipt step after the config has been written. */
export function receiptStep(model: Model, receipt: string | null): Model {
  return { ...model, screen: { kind: "wizard", step: "receipt" }, receipt, credential: "", preview: null, busy: false };
}

export async function copyJoinReceipt(
  model: Model,
  write: (text: string) => Promise<void>,
  commit: (update: (current: Model) => Model) => void,
): Promise<void> {
  if (!model.receipt) return;
  try {
    await write(model.receipt);
  } catch {
    commit(current => current.receipt === model.receipt
      ? setNotice(current, "无法写入剪贴板，请查看回执并手动复制，或重试。") : current);
    return;
  }
  showSuccess("已复制回执，请交给邀请方。", commit, model.receipt);
}

export function withSuccess(model: Model, notice: string): Model {
  return { ...model, notice, successToken: Symbol() };
}

export function expireSuccess(token: symbol, commit: (update: (current: Model) => Model) => void): void {
  setTimeout(() => commit(current => current.successToken === token
    ? setNotice(current, null) : current), 3000);
}

export function showSuccess(
  message: string,
  commit: (update: (current: Model) => Model) => void,
  receipt?: string,
): void {
  const token = Symbol();
  commit(current => !receipt || current.receipt === receipt
    ? { ...current, successToken: token, notice: message } : current);
  expireSuccess(token, commit);
}

export function finishReceipt(model: Model, snapshot: AppSnapshot): Model {
  return finishAddMember(model, snapshot);
}

export function openEdit(model: Model): Model {
  const identities = networkIdentities(model.snapshot);
  const first = identities[0] ?? null;
  return {
    ...model,
    screen: { kind: "edit" },
    networkName: model.snapshot?.config?.network_name ?? "",
    personalNote: model.snapshot?.personal_note ?? "",
    localDisplayName: model.snapshot?.local_display_name ?? "",
    identityId: first?.id ?? null,
    identityNetworkName: first?.name ?? "",
    identityDeviceName: first?.creator_device ?? "",
    error: null,
  };
}

/** The selected version-2 network identity record, if any. */
export function selectedNetworkIdentity(model: Model): NetworkIdentitySummary | null {
  if (!model.identityId) return null;
  return networkIdentities(model.snapshot).find(identity => identity.id === model.identityId) ?? null;
}

/** Select one identity record into the settings editor. */
export function selectNetworkIdentity(model: Model, id: string): Model {
  const identity = networkIdentities(model.snapshot).find(record => record.id === id);
  if (!identity) return model;
  return {
    ...model,
    identityId: identity.id,
    identityNetworkName: identity.name,
    identityDeviceName: identity.creator_device,
    error: null,
  };
}

export function updateIdentityNetworkName(model: Model, value: string): Model {
  return { ...model, identityNetworkName: value };
}

export function updateIdentityDeviceName(model: Model, value: string): Model {
  return { ...model, identityDeviceName: value };
}

/** Validation issue for saving the selected identity's names (ticket 14). */
export function identityDraftIssue(model: Model): string | null {
  if (!model.identityId) return "请先选择或创建网络身份";
  return networkNameIssue(model.identityNetworkName) ?? networkIdentityDeviceIssue(model.identityDeviceName);
}

/** Merge a created/renamed identity summary into the snapshot and editor. */
export function applyNetworkIdentity(model: Model, identity: NetworkIdentitySummary): Model {
  const snapshot = model.snapshot;
  if (!snapshot) return model;
  const existing = networkIdentities(snapshot);
  const networks = existing.some(record => record.id === identity.id)
    ? existing.map(record => record.id === identity.id ? identity : record)
    : [...existing, identity];
  return {
    ...model,
    snapshot: { ...snapshot, networks, networks_error: null },
    identityId: identity.id,
    identityNetworkName: identity.name,
    identityDeviceName: identity.creator_device,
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

function updatedDiagnostics(data: Diagnostics | null, engine: EngineView): Diagnostics | null {
  if (!data) return null;
  const same = data.engine.instance_id === engine.instance_id;
  return { ...data, engine, engine_log_tail: same ? data.engine_log_tail : null };
}

export function toggleDiagnostics(model: Model): Model {
  return {
    ...model,
    diagnosticsOpen: !model.diagnosticsOpen,
    diagnostics: model.diagnosticsOpen ? null : model.diagnostics,
  };
}

export function setDiagnostics(model: Model, diagnostics: Diagnostics): Model {
  const current = model.snapshot?.engine;
  if (current && (current.instance_id !== diagnostics.engine.instance_id ||
      current.phase !== diagnostics.engine.phase ||
      BigInt(current.event_seq ?? 0) > BigInt(diagnostics.engine.event_seq ?? 0))) {
    return { ...model, diagnostics: updatedDiagnostics(diagnostics, current) };
  }
  return { ...model, diagnostics };
}

export function setBusy(model: Model, busy: boolean): Model {
  return { ...model, busy };
}

function connectionFailure(peer: string, error: UiError | null, canRetry: boolean): string {
  const reason = error?.code === "transport.no_direct_path"
    ? "无法建立直连，不会通过中继转发。请检查双方网络和防火墙。"
    : `${error?.message_zh ?? "连接失败"}。`;
  const retry = canRetry ? "可用原地址重试。" : "";
  return `${peer}：${reason}已保存的成员和地址保留。${retry}`;
}

export function setError(model: Model, error: UiError | null): Model {
  const target = model.pairingPeer;
  if (target && error?.code === "transport.no_direct_path") {
    error = { ...error, message_zh: connectionFailure(target, error, true), detail: null };
  } else if (target && error && ["pairing.invalid_text", "pairing.peer_mismatch", "pairing.code_mismatch"].includes(error.code)) {
    error = {
      ...error,
      message_zh: `${target}：${error.message_zh}。已保存的成员和地址保留，请核对对象后重新粘贴。`,
      detail: null,
    };
  }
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

/**
 * Required creator-device name for a version-2 network identity (ticket 14).
 * Unlike the optional local display name, an identity record always carries a
 * non-empty device name, so empty input is rejected.
 */
export function networkIdentityDeviceIssue(value: string): string | null {
  const text = value.trim();
  if (text === "") {
    return "设备名不能为空";
  }
  if ([...text].length > MAX_NETWORK_NAME_CHARS) {
    return "设备名最多 64 个字符";
  }
  if (CONTROL_CHARS.test(text)) {
    return "设备名不能包含控制字符";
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
    if (text.startsWith("p2pack1:")) return "这是加入回执，应交给邀请方。请向对方索取入网凭证。";
    const hint = connectionHint(text);
    if (hint) return `这是连接${hint.kind === "invite" ? "邀请" : "应答"}，请先向邀请方索取入网凭证。`;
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
  if (value.trim().startsWith("p2pjoin1:")) return "这是入网凭证，请对方确认加入后发回回执。";
  const hint = connectionHint(value);
  if (hint) return `这是连接${hint.kind === "invite" ? "邀请" : "应答"}，请粘贴对方的加入回执。`;
  return base64BodyIssue(value.trim(), "p2pack1:", "回执");
}

/** Connection-stage `p2pnet1:` INVITE or REPLY. */
export function connectionInviteIssue(value: string): string | null {
  return base64BodyIssue(value.trim(), "p2pnet1:", "连接邀请文本");
}

export function connectionHint(value: string) {
  const text = value.trim();
  if (connectionInviteIssue(text)) return null;
  try {
    const { sdk, ip } = JSON.parse(atob(text.slice("p2pnet1:".length)));
    if (typeof sdk !== "string" || !/^P2PR-(INV|REP)2-[\w-]+$/.test(sdk)) return null;
    const peer = typeof ip === "number" ? `10.77.0.${ip}`
      : typeof ip === "string" && ip.startsWith(".") ? `10.77.0${ip}` : ip;
    if (typeof peer !== "string" || peerAddressIssue(peer)) return null;
    return { peer, kind: sdk.startsWith("P2PR-INV2-") ? "invite" : "reply" };
  } catch {
    return null;
  }
}

export function waitingForReply(model: Model, peer: string): boolean {
  return model.paused[peer]?.step === "invite" || (!!model.oneTimeInvite && peer === model.pairingPeer) ||
    peerRows(model).some(row => row.ip === peer && row.state === "pairing") ||
    reservationCandidates(model).some(row => row.assigned === peer && row.session === "pairing");
}

export function connectionInputIssue(model: Model): string | null {
  const value = model.connectionInput.trim();
  if (value.startsWith("p2pjoin1:")) return "这是入网凭证，已有成员无需重新加入。";
  if (value.startsWith("p2pack1:")) return "这是加入回执，请在邀请管理中核对。";
  const hint = connectionHint(value);
  if (!hint) return "请粘贴完整的连接邀请或应答。";
  if (hint.peer === model.snapshot?.config?.virtual_ip) return "这是本机的文本，请粘贴对方发来的文本。";
  if (model.pairingPeer && hint.peer !== model.pairingPeer) return `文本来自 ${hint.peer}，请粘贴 ${model.pairingPeer} 的文本。`;
  const saved = model.paused[hint.peer];
  if (model.crossedReply || saved?.crossedReply) {
    return hint.kind === "reply" ? null : "已接受对方邀请，请粘贴对方的连接应答。";
  }
  if (saved && saved.step !== "invite") return "已接受邀请或提交应答，请继续原连接。";
  if (hint.kind === "reply" && !waitingForReply(model, hint.peer)) return `找不到等待 ${hint.peer} 应答的连接。`;
  return null;
}

/** Manual pairing address must be a 10.77.0.x host address. */
export function peerAddressIssue(value: string): string | null {
  const text = value.trim();
  if (text === "") {
    return "请输入成员地址";
  }
  if (!/^10\.77\.0\.(?:[1-9]|[1-9]\d|1\d\d|2[0-4]\d|25[0-4])$/.test(text)) {
    return "请输入 10.77.0.1–10.77.0.254 之间的地址";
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

export function interruptionResult(
  model: Model,
  origin: EngineView,
  peer: string | null,
  view: EngineView | null,
): Model {
  const current = model.snapshot?.engine;
  if (!current || current.instance_id !== origin.instance_id ||
      (view?.instance_id && view.instance_id !== origin.instance_id) ||
      (current.phase === "stopping" && (peer || view?.phase === "running")) ||
      !["running", "stopping"].includes(current.phase)) return model;
  const next = view ? applyEngineView(model, view) : model;
  if (view && view.phase !== "running") return next;
  if (view && peer) {
    if (next === model && model.pairingPeer !== peer) return model;
    const latest = next.snapshot?.engine ?? current;
    const row = latest.status?.peers.find(row => row.ip === peer);
    if (row?.actions.includes("disconnect")) return checkResult(model, latest, { peer });
    if (latest.status && !row?.actions.includes("cancel_pairing")) {
      const result = next.screen.kind === "add-member" && next.pairingPeer === peer
        ? finishAddMember(next) : next;
      return withSuccess(forgetExchange(result, peer), `${peer}：已取消本次连接，成员和地址预留保留。`);
    }
  }
  return setError(setNotice(next, null), {
    code: "gui.unconfirmed", category: "engine", check: { peer },
    message_zh: `${peer ? `${peer}：取消连接` : "停止网络"}结果未确认。已保存记录保留，请核对当前状态。`,
  });
}

export function checkResult(model: Model, view: EngineView, check?: UiError["check"]): Model {
  if (view.instance_id && view.instance_id !== model.snapshot?.engine.instance_id) return model;
  const next = applyEngineView(model, view);
  if (next === model || !check || view.phase !== "running") return next;
  const peer = check.peer;
  const row = view.status?.peers.find(row => row.ip === peer);
  const state = row ? peerStateLabel(row.state) : "未找到活动连接";
  const message = peer
    ? `${peer}：当前${state}。${row?.state === "connected" ? "如需结束连接，请选择断开。" : ""}`
    : "网络仍在运行，可重新停止。";
  const checked = peer && next.pairingPeer === peer && !row?.actions.includes("cancel_pairing")
    ? finishAddMember(next) : next;
  return setNotice(setError(checked, null), message);
}

export function memberFailure(row: PeerRow): string | null {
  return row.state === "failed"
    ? connectionFailure(row.ip, row.last_failure, row.actions.includes("reprime")) : null;
}

/** Running-console title derived from the session overview. */
export function overviewText(status: EngineStatusSummary): string {
  switch (status.overview) {
    case "no_members":
      return status.peers.length ? "运行中 · 暂无连接" : "运行中 · 暂无成员";
    case "connecting":
      return status.peers.some(peer => peer.state === "pairing")
        ? "运行中 · 等待回应，可继续等待或取消本次连接"
        : "运行中 · 正在连接";
    case "connected":
      return `运行中 · 已连接 ${status.peer_connected}/${status.peer_total}`;
    case "partial_reconnect":
      return `运行中 · 已连接 ${status.peer_connected}/${status.peer_total} · ${
        status.peers.some(peer => peer.state === "failed") ? "部分成员连接失败"
          : status.peers.some(peer => peer.state === "reconnecting") ? "部分成员重连中" : "部分成员已离开"}`;
    case "reconnecting":
      return status.peers.every(peer => peer.state === "reconnecting")
        ? "运行中 · 全部成员重连中" : "运行中 · 部分成员重连中";
    case "members_failed":
      return status.peers.some(peer => peer.state === "failed")
        ? "运行中 · 暂无连接，成员连接失败" : "运行中 · 暂无连接";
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
        const ip = model.requestedIp.trim();
        const { first, occupied } = reservationRange(model);
        if (ip && (peerAddressIssue(ip) || Number(ip.split(".")[3]) < first || occupied.has(ip))) {
          return action("reserve-new", "新建预留", false, `地址越界、已占用或已预留，请改选 10.77.0.${first}–254 的可用地址`);
        }
        const available = engineRunning(model) || offlineReserveAvailable(model);
        return action(
          "reserve-new",
          "新建预留（分配新地址）",
          available && !model.busy,
          available
            ? busyReason
            : (offlineReserveReason(model) ?? "请先启动网络（引擎）"),
        );
      }
      const row = selectedReservation(model);
      if (!row) {
        return action("none", "继续", false, "所选预留已释放或不可用");
      }
      if (row.state === "acknowledged") {
        if (row.session === "pairing" || row.session === "connecting") {
          return action("cancel-invitation-attempt", "取消本次连接", engineRunning(model) && !model.busy, busyReason);
        }
        return action(
          "create-connection-invite",
          "立即发连接邀请",
          engineRunning(model) && !model.busy,
          engineRunning(model)
            ? busyReason
            : "生成连接邀请需要引擎运行；请先启动网络",
        );
      }
      const ackAvailable =
        engineRunning(model) || offlineReserveAvailable(model);
      return action(
        "paste-receipt",
        "粘贴对方回执",
        ackAvailable && !model.busy,
        ackAvailable
          ? busyReason
          : (offlineReserveReason(model) ?? "请先启动网络（引擎）"),
      );
    }
    case "await-credential":
      return action("none", "等待引擎生成凭证…", false, "请稍候");
    case "join-credential":
    case "review-receipt":
    case "await-receipt": {
      const issue = receiptIssue(model.receiptInput);
      const ackAvailable =
        engineRunning(model) || offlineReserveAvailable(model);
      return action(
        "review-receipt",
        "核对回执",
        issue === null && ackAvailable && !model.busy,
        issue ?? (!ackAvailable
          ? (offlineReserveReason(model) ?? "请先启动网络（引擎）")
          : busyReason),
      );
    }
    case "await-invite":
      return action("none", "正在生成连接邀请…", false, "请稍候");
    case "reply":
    case "invite":
    case "await-reply":
    case "paste-invite": {
      if (step === "reply" && !model.crossedReply) return action("none", "等待对方提交应答…", false, "无应用层超时；可取消");
      const hint = connectionHint(model.connectionInput);
      const reply = step === "reply" || (hint ? hint.kind === "reply" : step === "await-reply");
      const issue = connectionInputIssue(model);
      return action(reply ? "submit-reply" : "generate-reply",
        reply ? "提交应答并连接" : "接受对方邀请",
        !issue && engineRunning(model) && !model.busy,
        issue ?? (engineRunning(model) ? busyReason : "请先启动网络"));
    }
    case "await-confirmation":
      return action("none", "等待对方确认…", false, "无应用层超时；可取消");
    case "manual": {
      const issue = peerAddressIssue(model.manualPeer);
      return action(
        "create-manual-invite",
        "生成连接邀请",
        issue === null && engineRunning(model) && !model.busy,
        issue ??
          (engineRunning(model)
            ? busyReason
            : "手动配对需要引擎运行；请先启动网络"),
      );
    }
    case "lost":
      return (
        lostRecoveryAction(model) ??
        action("finish-add-member", "返回主控台", !model.busy, busyReason)
      );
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
    case "recovering":
      return action(
        "none",
        "恢复中…",
        false,
        "正在与引擎对账；完成前禁用所有操作",
      );
    case "stopping":
      return model.snapshot?.engine.stop_timeout
        ? action("check-engine", "核对停止结果", !model.busy, "引擎未退出，停止结果未确认；已保存配置保留。")
        : action("none", "停止中…", false, "正在清理虚拟网卡与路由");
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
            displayNameIssue(model.localDisplayName) ??
            (model.creatorIp.trim() ? peerAddressIssue(model.creatorIp) : null);
          return action(
            "complete-create",
            "完成配置",
            issue === null && !model.busy,
            issue ?? (model.busy ? "正在写入配置" : null),
          );
        }
        case "join": {
          const issue = joinCredentialIssue(model.credential) ?? displayNameIssue(model.localDisplayName) ??
            (model.preview ? null : "请先核对有效的入网凭证");
          return action(
            "complete-join",
            "确认加入",
            issue === null && !model.busy,
            issue ?? (model.busy ? "正在写入配置" : null),
          );
        }
        case "receipt":
          return action(
            "invite-after-save",
            "启动并进入邀请",
            !model.busy,
            model.busy ? "正在处理" : null,
          );
      }
    }
    case "add-member":
      return addMemberPrimary(model);
    case "edit": {
      const config = model.snapshot?.config;
      const issue = displayNameIssue(model.localDisplayName) ?? networkNameIssue(model.networkName) ??
        (config?.role !== "creator" && model.networkName !== config?.network_name ? "只有本机创建的网络可改名" : null) ??
        (CONTROL_CHARS.test(model.personalNote) || Array.from(model.personalNote).length > 256
          ? "个人备注最多 256 个字符，不能包含控制字符" : null);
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
      return [action("change-directory", "更改数据目录", enabled, null),
        action("toggle-diagnostics", "诊断", enabled, null)];
    case "configured":
      return [
        ...(offlineReserveAvailable(model)
          ? [
              action(
                "add-member-offline",
                "添加成员（离线预留）",
                !model.busy,
                model.busy ? "正在处理" : null,
              ),
            ]
          : []),
        action("open-edit", "网络设置", enabled, null),
        action("open-delete", "删除配置", enabled, null),
        action("toggle-diagnostics", "诊断", enabled, null),
      ];
    case "recovering":
      return [];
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
        model.snapshot?.engine.engine_pid != null
          ? action("check-engine", "核对引擎是否退出", enabled, null)
          : action("start-network", "恢复引擎（需管理员授权）", enabled, null),
        action("quit-app", "退出", !model.busy, null),
        action("toggle-diagnostics", "诊断", true, null),
      ];
    case "config-invalid":
      return [action("toggle-diagnostics", "诊断", enabled, null)];
    case "wizard":
      if (model.screen.step === "receipt") {
        return [action("finish-receipt", "稍后再说", enabled, null)];
      }
      return [action("cancel-wizard", "返回", enabled, null)];
    case "add-member": {
      const step = model.screen.step;
      const connecting = ["await-invite", "invite", "await-reply", "paste-invite", "reply", "await-confirmation"].includes(step);
      const stop = engineRunning(model) && (connecting || step === "await-credential" || model.pendingPairing)
        ? [action("stop-network", "停止网络", enabled || !!model.pendingPairing, null)] : [];
      if (step === "review-receipt" || step === "await-receipt" || step === "join-credential" || step === "reserve") {
        return [
          ...(step === "reserve" && !model.reservationSelection ? [] : [action("invitation-manager", "返回", enabled, null)]),
          action("finish-add-member", "稍后继续", enabled, null),
          ...stop,
        ];
      }
      const cancel = action(
        "cancel-add-member",
        connecting ? "取消本次连接" : "取消",
        enabled || (connecting && !!model.pendingPairing && !!model.pairingPeer),
        null,
      );
      if (step === "lost") {
        const recovery = lostRecoveryAction(model);
        return [
          ...(recovery
            ? [action("finish-add-member", "返回主控台", enabled, null)]
            : []),
          cancel,
        ];
      }
      if (step === "manual") {
        return [action("back-to-method", "返回上一步", enabled, null), cancel];
      }
      if (connecting) {
        return [action("finish-add-member", "稍后继续", enabled, null), cancel, ...stop];
      }
      return [cancel, ...stop];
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
      model.connectionInput.trim() !== "" ||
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

import "./styles.css";

import { api, type EngineEventPayload, type PairingCommandResponse } from "./api";
import {
  applyEngineEvent,
  acceptPreview,
  joinCredentialIssue,
  applyEngineView,
  awaitCredential,
  awaitInvite,
  backToMethod,
  beginRecovery,
  beginSavedInvite,
  applyNetworkIdentity,
  cancelAddMember,
  cancelWizard,
  checkResult,
  chooseAddMemberMethod,
  chooseRole,
  clearInviteAutoCopy,
  clearLostState,
  connectionHint,
  identityDraftIssue,
  memberFailure,
  continueAddMember,
  copyJoinReceipt,
  finishReceipt,
  enterJoinCredential,
  finishAddMember,
  finishRecovery,
  hydrate,
  interruptionResult,
  initialModel,
  enterReply,
  forgetExchange,
  pauseExchange,
  resumeExchange,
  connectionInputIssue,
  waitingForReply,
  markOneTimeLost,
  openDelete,
  openEdit,
  openManualPairing,
  offlineReserveAvailable,
  overviewText,
  peerRows,
  peerStateLabel,
  primaryAction,
  invitationManager,
  expireSuccess,
  withSuccess,
  invitationKey,
  prepareRevocations,
  confirmRevocations,
  engineRunning,
  processReceipt,
  receiptStep,
  receiptStepForAddMember,
  recoverAfterReload,
  recoveryPeer,
  replySent,
  reservationCandidates,
  reservationPreview,
  secondaryActions,
  selectNetworkIdentity,
  selectNewReservation,
  selectReservation,
  selectedReservation,
  setBusy,
  setClearReservationsConfirm,
  setCloseConfirmOpen,
  setDataDirError,
  setDataDirInput,
  setDeleteConfirmed,
  setDiagnostics,
  setDisconnectAllConfirm,
  setDisconnectConfirmPeer,
  setError,
  setManualPeer,
  setNotice,
  setReceiptInput,
  setStopConfirmOpen,
  startAddMember,
  startWizard,
  toggleDiagnostics,
  updateCredential,
  updateIdentityDeviceName,
  updateIdentityNetworkName,
  updateLocalDisplayName,
  updateNetworkName,
  wizardDirty,
  networkIdentities,
  selectedNetworkIdentity,
  type Action,
  type AppSnapshot,
  type EngineView,
  type Model,
  type PeerRow,
  type UiError,
} from "./model";
import {
  canAutoFocus,
  captureActiveField,
  controlSignature,
  fieldFocusOf,
  htmlHasField,
  restoreFieldFocus,
  screenIdentity,
  shouldRestoreFieldFocus,
  type FieldFocus,
} from "./focus";

const rootElement = document.querySelector<HTMLDivElement>("#app");
if (!rootElement) {
  throw new Error("missing #app root");
}
const root: HTMLDivElement = rootElement;

let model: Model = initialModel();

// Last field the user focused, kept across re-renders and visibility loss.
// `lastFieldFocusScreen` scopes it to the screen it came from: a field from a
// previous screen must never be restored after a screen change (ticket 44).
let lastFieldFocus: FieldFocus | null = null;
let lastFieldFocusScreen: string | null = null;

// Pointer gesture state while a primary button is held down. Re-rendering or
// stealing focus between pointerdown and click would replace the button node
// or move focus away, swallowing the click after a window switch (ticket 44).
let pointerGestureActive = false;
let renderDeferred = false;
let lastRenderedHtml: string | null = null;
// Signature of the controls (fields/actions) in the last committed markup, used
// to decide whether a render may skip rebuilding while the user types.
let lastRenderedControls: string | null = null;

// True while an IME composition is in progress. A full innerHTML rebuild would
// abort the composition and drop or duplicate the candidate text (ticket 44).
let composing = false;
let renderDeferredWhileComposing = false;
// True when render() skipped a DOM rebuild because the user is typing into a
// field that survives; the pending markup is flushed once the field loses focus.
let typingRenderSkipped = false;
// Set when the user switches to "new reservation" so the address field can take
// focus after the next rebuild (ticket 44).
let pendingReservationFocus = false;

/** Screen key used to scope focus restoration. */
function currentScreenKey(): string {
  return screenIdentity(model.screen);
}

function esc(value: string): string {
  return value.replace(
    /[&<>"']/g,
    (char) =>
      ({
        "&": "&amp;",
        "<": "&lt;",
        ">": "&gt;",
        '"': "&quot;",
        "'": "&#39;",
      })[char] ?? char,
  );
}

function successNotice(message: string): void {
  model = withSuccess(model, message);
  render();
}

let scheduledSuccess: symbol | undefined;

/** Auto-copy a freshly generated INVITE; failure keeps the manual copy button. */
async function autoCopyInvite(text: string): Promise<void> {
  const clipboard =
    typeof navigator !== "undefined" ? navigator.clipboard : undefined;
  if (!clipboard || typeof clipboard.writeText !== "function") {
    // No clipboard API (WebView2/older engines): do not fail silently; keep the
    // same manual-copy guidance as a rejected write (ticket 41).
    if (currentOutput() === text) {
      model = setNotice(model, "无法写入剪贴板，请选中文本手动复制，或重试。");
      render();
    }
    return;
  }
  try {
    await clipboard.writeText(text);
  } catch {
    if (currentOutput() === text) {
      model = setNotice(model, "无法写入剪贴板，请选中文本手动复制，或重试。");
      render();
    }
    return;
  }
  if (currentOutput() === text) {
    successNotice("已复制，请发给对方。");
  }
}

function icon(path: string): string {
  return `<svg class="icon" viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor"
    stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="${path}"/></svg>`;
}

function headerHtml(): string {
  const home = model.screen.kind === "configured" || model.screen.kind === "running";
  return `<header class="topbar">
    <div class="brand"><svg viewBox="0 0 34 34" aria-hidden="true">
      <rect width="34" height="34" rx="10" fill="#3755ec"/>
      <path d="M9 12 25 8 18 25Z" stroke="white" stroke-width="2" fill="none"/>
      <g fill="white"><circle cx="9" cy="12" r="3.5"/><circle cx="25" cy="8" r="3.5"/><circle cx="18" cy="25" r="3.5"/></g>
    </svg>P2P Net</div>
    ${home ? `<button class="btn ghost" data-action="open-edit" ${model.busy ? "disabled" : ""}>
      ${icon("M2 7h4m5 0h11M2 17h11m5 0h4M6 5h5v4H6zM13 15h5v4h-5z")}网络设置</button>` : ""}
    <button class="btn ghost" data-action="toggle-diagnostics" ${model.screen.kind === "recovering" ? "disabled" : ""}>诊断</button>
  </header>`;
}

function render(): void {
  renderClearPendingInviteCopy();
  if (pointerGestureActive) {
    renderDeferred = true;
    return;
  }
  // An innerHTML swap aborts an active IME composition and drops its candidate
  // text. Defer the rebuild until composition ends (ticket 44).
  if (composing) {
    renderDeferredWhileComposing = true;
    return;
  }
  renderDeferred = false;
  const focused = captureActiveField(root);
  if (focused) {
    lastFieldFocus = focused;
    lastFieldFocusScreen = currentScreenKey();
  }
  const html = shellHtml();
  const controls = controlSignature(html);
  if (html === lastRenderedHtml) {
    syncActions();
    void syncWizardDirty();
    return;
  }
  // While the user is typing, the value is already in the DOM and the markup
  // came from the same model. Rebuilding would at best churn the node and at
  // worst drop a keystroke; only rebuild when the screen's controls change
  // (e.g. an action id flips or a field appears) or the focused field would
  // disappear (ticket 44). Do not record the new markup: the DOM still shows
  // the old one, so a later render (e.g. after focusout) must rebuild it.
  if (focused && htmlHasField(html, focused) && controls === lastRenderedControls) {
    typingRenderSkipped = true;
    syncActions();
    syncInlineFeedback();
    void syncWizardDirty();
    return;
  }
  lastRenderedHtml = html;
  lastRenderedControls = controls;
  root.innerHTML = html;
  typingRenderSkipped = false;
  syncActions();
  if (!restoreFieldFocus(root, focused)) {
    focusNewReservationField();
  }
  void syncWizardDirty();
}

/**
 * When the user just switched to "new reservation", put the caret in the
 * address field so they can type immediately — but never steal it from a
 * pointer gesture, another text field or an active IME composition
 * (ticket 44).
 */
function focusNewReservationField(): void {
  if (!pendingReservationFocus) {
    return;
  }
  if (model.screen.kind !== "add-member" || model.screen.step !== "reserve" ||
      model.reservationSelection?.kind !== "new") {
    pendingReservationFocus = false;
    return;
  }
  const field = root.querySelector<HTMLInputElement>('[data-field="requested-ip"]');
  if (!field) {
    return;
  }
  const textInputFocused = isTextFieldLike(document.activeElement) && document.activeElement !== field;
  if (!canAutoFocus({
    exists: true,
    disabled: field.disabled,
    pointerDown: pointerGestureActive,
    textInputFocused,
    composing,
  })) {
    return;
  }
  pendingReservationFocus = false;
  field.focus({ preventScroll: true });
}

/** Flush a render skipped while a text field was focused, once it loses focus. */
function flushTypingRender(): void {
  if (!typingRenderSkipped) {
    return;
  }
  typingRenderSkipped = false;
  render();
}

/** Full-page markup for the current model. */
function shellHtml(): string {
  return `
    ${headerHtml()}
    ${model.error ? errorBanner(model.error) : ""}
    ${model.notice ? `<div class="banner info" data-notice role="status">${esc(model.notice)}</div>` : ""}
    <main class="content">${screenHtml()}</main>
    ${diagnosticsOverlay()}
    ${closeModal()}
    ${stopModal()}
    ${disconnectModal()}
    ${disconnectAllModal()}
    ${clearReservationsModal()}
  `;
}

/** Consume a pending one-time INVITE auto-copy and expire stale success banners. */
function renderClearPendingInviteCopy(): void {
  const pendingInviteCopy = model.inviteAutoCopy;
  if (pendingInviteCopy !== null) {
    model = clearInviteAutoCopy(model);
    if (currentOutput() === pendingInviteCopy) {
      void autoCopyInvite(pendingInviteCopy);
    }
  }
  for (const [ip, sample] of linkSamples) {
    if (!engineRunning(model) || sample.instance !== model.snapshot?.engine.instance_id ||
        !peerRows(model).some(row => row.ip === ip && row.state === "connected")) clearSample(ip);
  }
  if (model.successToken && scheduledSuccess !== model.successToken) {
    scheduledSuccess = model.successToken;
    expireSuccess(scheduledSuccess, update => {
      const next = update(model);
      if (next === model) return;
      model = next;
      root.querySelector("[data-notice]")?.remove();
    });
  }
}

/**
 * Update the two inline feedback slots that follow typed input without
 * rebuilding the page (ticket 44): the join-credential preview and the
 * connection-text hint. The focused input must survive untouched, so only
 * their existing nodes' text changes in place.
 */
function syncInlineFeedback(): void {
  if (!isTextFieldLike(document.activeElement)) {
    return;
  }
  const preview = root.querySelector("#join-preview");
  if (preview) {
    preview.textContent = previewText();
  }
  const hint = root.querySelector("[data-exchange-hint]");
  if (hint) {
    hint.textContent = exchangeHintText();
  }
}

/**
 * Update the network-identity editor in place (ticket 14/44): follow the draft's
 * validation message and the save button's disabled state without rebuilding
 * the page and losing focus on every keystroke.
 */
function syncIdentityEditor(): boolean {
  const issue = identityDraftIssue(model);
  const message = root.querySelector<HTMLElement>("[data-identity-issue]");
  const save = root.querySelector<HTMLButtonElement>('[data-action="save-network-identity"]');
  if (!message && !save) {
    return false;
  }
  if (message) {
    message.textContent = issue ?? "";
    message.hidden = !issue;
  }
  if (save) {
    save.disabled = model.busy || issue !== null;
  }
  return true;
}

/**
 * Apply a typing-only model change without rebuilding the page, or fall back to
 * a full render when the affected nodes are not present (e.g. a non-DOM test
 * stub). Returns whether the in-place update applied.
 */
function applyInplace(update: () => boolean): boolean {
  if (update()) {
    return true;
  }
  render();
  return false;
}

function isTextFieldLike(element: Element | null): boolean {
  return element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement;
}

/** Flush a render deferred for an IME composition once it ends. */
function flushCompositionRender(): void {
  if (!renderDeferredWhileComposing || composing) {
    return;
  }
  renderDeferredWhileComposing = false;
  // Next task: the final `input`/`compositionend` for this IME session must
  // update the model before the DOM is rebuilt.
  window.setTimeout(() => {
    if (!composing && model) render();
  }, 0);
}

root.addEventListener("compositionstart", () => {
  composing = true;
});
root.addEventListener("compositionend", () => {
  composing = false;
  flushCompositionRender();
});

function endPointerGesture(): void {
  if (!pointerGestureActive) {
    return;
  }
  // Flush in the next task so a click dispatched right after pointerup can
  // render its action first and cancel this deferred render.
  pointerGestureActive = false;
  if (renderDeferred) {
    window.setTimeout(() => {
      if (!pointerGestureActive && renderDeferred) {
        render();
      }
    }, 0);
  }
}

root.addEventListener("pointerdown", (event) => {
  if (event.button === 0 && event.pointerType !== "touch") {
    pointerGestureActive = true;
  }
});
window.addEventListener("pointerup", endPointerGesture);
window.addEventListener("pointercancel", endPointerGesture);
window.addEventListener("blur", endPointerGesture);

function errorBanner(error: UiError): string {
  return `<div class="banner error" role="alert">${esc(error.message_zh)}${
    error.detail && !["configured", "running", "engine-error"].includes(model.screen.kind)
      ? `<span class="detail">${esc(error.detail)}</span>` : ""
  }${error.check ? `<button class="btn secondary" data-action="check-engine" ${model.busy ? "disabled" : ""}>核对当前状态</button>` : ""}</div>`;
}

function errorBox(error: UiError | null): string {
  if (!error) {
    return "";
  }
  return `<p class="field-error" role="alert">${esc(error.message_zh)}${
    error.detail ? `（${esc(error.detail)}）` : ""
  }</p>`;
}

function actionButton(action: Action, kind: "primary" | "secondary" | "danger"): string {
  return `<div class="action" data-action-wrap="${esc(action.id)}">
    <button class="btn ${kind}" data-action="${esc(action.id)}" ${
      action.enabled ? "" : "disabled"
    }>${esc(action.label)}</button>
    ${action.reason ? `<span class="reason" data-reason="${esc(action.id)}">${esc(action.reason)}</span>` : ""}
  </div>`;
}

function screenHtml(): string {
  switch (model.screen.kind) {
    case "loading":
      return `<section class="card"><p class="muted">正在读取配置…</p></section>`;
    case "data-dir":
      return dataDirHtml();
    case "unconfigured":
      return wizardHtml();
    case "configured":
    case "running":
      return dashboardHtml();
    case "starting":
      return startingHtml();
    case "stopping":
      return stoppingHtml();
    case "needs-admin":
      return needsAdminHtml();
    case "engine-error":
      return engineErrorHtml();
    case "recovering":
      return `<section class="card">
        <div class="status-row">
          <h1>恢复中</h1>
          <span class="badge">对账</span>
        </div>
        <p class="muted">WebView 重建后正在用快照与事件序号与引擎对账。完成前禁用所有操作；一次性文本无法恢复。</p>
        <div class="actions">${actionButton(primaryAction(model), "primary")}</div>
      </section>`;
    case "config-invalid":
      return `<section class="card">
        <h1>配置无法读取</h1>
        <p class="muted">为避免把损坏的配置当成“尚未配置”，应用已停止在这里。</p>
        ${errorBox(model.snapshot?.config_error ?? null)}
        <div class="actions">${actionButton(primaryAction(model), "danger")}
          ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
      </section>`;
    case "wizard":
      return wizardHtml();
    case "add-member":
      return addMemberHtml();
    case "edit":
      return editHtml();
    case "delete":
      return deleteHtml();
  }
}

function dataDirHtml(): string {
  const reason = model.dataDirError ?? model.snapshot?.data_dir_error ?? null;
  return `<section class="card">
    <h1>选择数据目录</h1>
    <p class="muted">配置与预留文件保存在这里。默认目录是
      <code>${esc(model.snapshot?.default_data_dir ?? "")}</code>。</p>
    <label class="field">
      <span>数据目录</span>
      <div class="row">
        <input id="data-dir-input" data-field="data-dir" spellcheck="false"
          value="${esc(model.dataDirInput)}" autocomplete="off" />
        <button class="btn secondary" data-action="browse-data-dir">浏览…</button>
      </div>
    </label>
    ${errorBox(reason)}
    <div class="actions">${actionButton(primaryAction(model), "primary")}
      ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
    <p class="hint">必须使用绝对路径；不接受盘符根目录、UNC 网络路径、符号链接或重解析点。</p>
  </section>`;
}

function notesKey(snapshot: AppSnapshot): string {
  return JSON.stringify(["member-notes", snapshot.data_dir, snapshot.config?.virtual_ip]);
}

function memberNotes(snapshot: AppSnapshot): Record<string, string> {
  try {
    const stored = JSON.parse(localStorage.getItem(notesKey(snapshot)) ?? "{}");
    return Object.fromEntries((snapshot.config?.peers ?? []).map(({ ip }) =>
      [ip, typeof stored?.[ip] === "string" ? stored[ip] : ""]));
  } catch {
    return {};
  }
}

function landscape(): string {
  return `<svg class="landscape" viewBox="0 0 420 200" aria-hidden="true">
    <defs><linearGradient id="dawn" x2="0" y2="1"><stop stop-color="#fff4ca"/><stop offset="1" stop-color="#ffbd9e"/></linearGradient></defs>
    <circle cx="288" cy="98" r="85" fill="none" stroke="white" stroke-width="24" opacity=".08"/>
    <circle cx="288" cy="98" r="73" fill="white" opacity=".15"/>
    <circle cx="288" cy="98" r="50" fill="url(#dawn)"/>
    <path d="M54 200 174 106 233 137 292 96 358 122 420 64V200Z" fill="#aabbff"/>
    <path d="M0 200 139 108 188 143 231 126 264 138 313 122 364 137 420 111V200Z" fill="#7895f6"/>
    <path d="M44 200 160 149 250 167 332 125 368 139 420 111V200Z" fill="#4969d8"/>
    <path d="M90 200 211 175 271 185 341 158 389 151 420 138V200Z" fill="#2947b0"/>
    <path d="M96 121Q159 17 236 76T371 46" stroke="white" stroke-dasharray="3 5" opacity=".8" fill="none"/>
    <g fill="#a1ffea" stroke="#ffffff50" stroke-width="5">
      <circle cx="96" cy="121" r="7"/><circle cx="236" cy="76" r="7"/><circle cx="371" cy="46" r="7"/>
    </g>
  </svg>`;
}

const linkSamples = new Map<string, {
  instance: string;
  generation: number;
  latency: number;
  expires: number;
  timer: ReturnType<typeof setTimeout>;
}>();
const sampleLifetimeMs = 3000;
const goodRttLimitMs = 80;
const fairRttLimitMs = 200;

function clearSample(ip: string): void {
  clearTimeout(linkSamples.get(ip)?.timer);
  linkSamples.delete(ip);
}

function observeQuality(event: unknown): void {
  const instance = model.snapshot?.engine.instance_id;
  if (!instance || !engineRunning(model) || !event || typeof event !== "object") return;
  if ("PeerState" in event) {
    const state = event.PeerState as { peer?: string } | null;
    if (state?.peer) clearSample(state.peer);
  }
  if (!("LinkStats" in event)) return;
  const sample = event.LinkStats as { peer?: string; stats?: { generation: number; rtt_ms: number | null } } | null;
  const ip = sample?.peer;
  if (!ip || !peerRows(model).some(row => row.ip === ip && row.state === "connected")) return;
  const previous = linkSamples.get(ip);
  clearSample(ip);
  const stats = sample?.stats;
  if (!stats || stats.rtt_ms === null || !Number.isFinite(stats.rtt_ms) || stats.rtt_ms < 0) return;
  const now = performance.now();
  const latency = previous && previous.expires > now && previous.generation === stats.generation
    ? (previous.latency + stats.rtt_ms) / 2 : stats.rtt_ms;
  const timer = setTimeout(() => {
    linkSamples.delete(ip);
    if (model.screen.kind === "running") render();
  }, sampleLifetimeMs);
  linkSamples.set(ip, { instance, generation: stats.generation, latency, expires: now + sampleLifetimeMs, timer });
}

function qualityHtml(ip: string): string {
  const sample = linkSamples.get(ip);
  if (!sample || sample.expires <= performance.now()) return `<span class="no-sample">暂无数据</span>`;
  const level = sample.latency < goodRttLimitMs ? "good" : sample.latency < fairRttLimitMs ? "fair" : "poor";
  const label = { good: "好", fair: "一般", poor: "差" }[level];
  return `<span data-quality="${level}" title="连接质量：${label}"><span class="bars" aria-hidden="true"><i></i><i></i><i></i></span>${label}</span>`;
}

function deviceHtml(ip: string, name: string, row?: PeerRow): string {
  const failure = row && memberFailure(row);
  return `<li class="device-row" data-peer-row="${esc(ip)}">
    <div class="device-name"><span class="device-icon">${icon("M3 4h18v13H3zM12 17v4m-5 0h10")}</span>
      <strong>${esc(name || "未命名设备")}</strong></div>
    <code>${esc(ip)}</code>
    <div class="device-state">${row ? peerStateLabel(row.state) : engineRunning(model) ? "等待状态" : "未连接"}
      ${row?.state === "connected" ? qualityHtml(ip) : ""}</div>
    <div class="device-actions">${row?.actions.map(action => peerRowActionButton(row, action)).join("") ?? ""}</div>
    ${row?.unpersisted ? `<div class="warn">连接尚未保存</div>` : ""}
    ${failure && failure !== model.error?.message_zh ? `<div class="peer-failure" role="alert">${esc(failure)}</div>` : ""}
  </li>`;
}

function dashboardHtml(): string {
  const snapshot = model.snapshot;
  const config = snapshot?.config;
  if (!snapshot || !config) return `<section class="card">网络信息不可用。</section>`;
  const running = engineRunning(model);
  const status = running ? snapshot.engine.status : null;
  const saved = config.peers ?? [];
  const notes = memberNotes(snapshot);
  const devices = status?.peers ?? saved;
  const pending = running && !status?.reservations ? "—" : reservationCandidates(model).length;
  const state = !running ? "网络未启动" : !status ? "网络运行中 · 正在更新设备状态"
    : status.overview === "connected" ? "网络运行中" : `网络${overviewText(status)}`;
  const disabled = model.busy ? "disabled" : "";
  const invite = running || offlineReserveAvailable(model);
  return `<section class="dashboard">
    <div class="network-hero">
      ${landscape()}
      <div class="network-state ${running ? "active" : ""}">${esc(state)}</div>
      <h1>${esc(config.network_name)}</h1>
      <div class="local-device">${esc(snapshot.local_display_name || "未命名设备")}<span>·</span>${esc(config.virtual_ip)}</div>
      <div class="hero-actions">
        ${!running ? `<button class="btn" data-action="start-network" ${disabled}>启动网络</button>` : ""}
        ${invite ? `<button class="btn" data-action="invite-device" ${disabled}>${icon("M12 3v18M3 12h18")}邀请设备</button>` : ""}
        ${running ? `<button class="btn" data-action="paste-connection" ${disabled}>${icon("M8 5H4v17h16V5h-4M8 2h8v5H8zM8 12h8m-8 5h5")}粘贴连接信息</button>
          <button class="btn" data-action="stop-network" ${disabled}>停止网络</button>` : ""}
      </div>
    </div>
    <nav class="sections" aria-label="网络内容">
      <span aria-current="page">设备 <span>${devices.length}</span></span>
      <button data-action="manage-invites" ${disabled}>邀请管理 <span>${pending}</span></button>
      <small>${!running ? "启动网络后可连接设备" : status ? `${status.peers.filter(peer => peer.state === "connected").length} 台已连接` : "等待状态"}</small>
    </nav>
    ${devices.length ? `<ul class="devices">${devices.map((peer, index) => deviceHtml(peer.ip,
      notes[peer.ip] || saved.find(item => item.ip === peer.ip)?.label || peer.label || "", status?.peers[index])).join("")}</ul>`
      : `<p class="empty-devices">${running && !status ? "正在更新设备列表…" : invite ? "暂无设备，选择“邀请设备”开始。" : "暂无设备，请先启动网络。"}</p>`}
  </section>`;
}

function startingHtml(): string {
  const waiting = model.screen.kind === "starting" && model.screen.waitingUac;
  return `<section class="card">
    <div class="status-row">
      <h1>${waiting ? "等待管理员授权" : "启动中"}</h1>
      <span class="badge">${waiting ? "UAC" : "启动中"}</span>
    </div>
    <p class="muted">${waiting
      ? "系统弹窗要求管理员授权。应用不能替你点击“允许”；取消会回到“需要管理员授权”。"
      : "引擎已启动，正在创建虚拟网卡、地址与路由。"}</p>
    ${errorBox(model.snapshot?.engine.message ?? null)}
    <div class="actions">${actionButton(primaryAction(model), "primary")}</div>
  </section>`;
}

const pendingRows = new Set<string>();

function rowKey(peer: string): string {
  return `${model.snapshot?.engine.instance_id}/${peer}`;
}

async function runRowAction(peer: string, task: () => Promise<void>): Promise<void> {
  const key = rowKey(peer);
  if (pendingRows.has(key)) return;
  pendingRows.add(key);
  render();
  try {
    await task();
  } finally {
    pendingRows.delete(key);
    render();
  }
}

function disconnectLabel(row: PeerRow): string {
  return row.state === "reconnecting" ? "停止重连" : "断开";
}

function peerRowActionButton(row: PeerRow, rowAction: string): string {
  if (pendingRows.has(rowKey(row.ip))) return `<button class="btn secondary small" disabled>处理中…</button>`;
  const label =
    rowAction === "disconnect"
      ? disconnectLabel(row)
      : rowAction === "cancel_pairing"
        ? "取消"
        : row.state === "failed" ? "重试" : "连接";
  const kind = rowAction === "reprime" ? "primary" : "secondary";
  return `<button class="btn ${kind} small" data-action="row-action"
    data-peer="${esc(row.ip)}" data-row-action="${esc(rowAction)}">${label}</button>`;
}

function stoppingHtml(): string {
  const engine = model.snapshot?.engine;
  return `<section class="card">
    <div class="status-row">
      <h1>停止中</h1>
      <span class="badge">清理中</span>
    </div>
    <p class="muted">正在清理会话、删除虚拟网卡与 <code>10.77.0.0/24</code> 路由。默认路由与 DNS 不受影响。</p>
    ${engine && engine.stop_timeout
      ? `<p class="warn">${esc(
          engine.message?.message_zh ?? "引擎未退出，可能仍在清理",
        )}</p>`
      : ""}
    <div class="actions">${actionButton(primaryAction(model), "primary")}</div>
  </section>`;
}

function needsAdminHtml(): string {
  const message = model.snapshot?.engine.message ?? null;
  return `<section class="card">
    <div class="status-row">
      <h1>需要管理员授权</h1>
      <span class="badge warn-badge">未启动</span>
    </div>
    <p class="muted">配置未改变，也没有写入任何管理员级配置。你可以重新请求授权、查看原因，或返回主控台。</p>
    ${errorBox(message)}
    ${message ? `<p class="hint">错误码：<code>${esc(message.code)}</code></p>` : ""}
    <div class="actions">${actionButton(primaryAction(model), "primary")}</div>
    <div class="actions secondary">${secondaryActions(model)
      .map((action) => actionButton(action, "secondary"))
      .join("")}</div>
  </section>`;
}

function engineErrorHtml(): string {
  const message = model.snapshot?.engine.message ?? null;
  return `<section class="card">
    <div class="status-row">
      <h1>引擎错误</h1>
      <span class="badge error-badge">停止与清理结果未确认</span>
    </div>
    <p class="muted">已保存的配置与成员记录保留。请先等待原引擎退出。恢复引擎需要管理员授权，可能中断其他连接；恢复后请核对成员和地址。一次性文本无法恢复。</p>
    ${message ? `<p class="field-error" role="alert">${esc(message.message_zh)}</p>` : ""}
    <div class="actions">${actionButton(primaryAction(model), "primary")}</div>
    <div class="actions secondary">${secondaryActions(model)
      .map((action) => actionButton(action, "secondary"))
      .join("")}</div>
  </section>`;
}

function wizardHtml(): string {
  const step = model.screen.kind === "wizard" ? model.screen.step : "role";
  if (step === "role") {
    return `<section class="card">
      <h1>设置虚拟局域网</h1>
      <p class="muted">连接自己的多台设备，或与其他人加入同一个网络。</p>
      <div class="role-grid">
        <button class="role ${model.role === "create" ? "selected" : ""}" data-action="role-create">
          <strong>创建网络</strong><span>设置网络名称，保存后再决定是否邀请其他设备</span>
        </button>
        <button class="role ${model.role === "join" ? "selected" : ""}" data-action="role-join">
          <strong>加入网络</strong><span>粘贴邀请方发来的入网凭证，核对后加入</span>
        </button>
      </div>
      <div class="actions">${secondaryActions(model).map(action => actionButton(action, "secondary")).join("")}</div>
    </section>`;
  }
  if (step === "create") {
    return `<section class="card">
      <h1>创建网络</h1>
      <label class="field"><span>网络名（必填）</span>
        <input data-field="network-name" value="${esc(model.networkName)}" autocomplete="off" />
      </label>
      <label class="field"><span>本机显示名（可选）</span>
        <input data-field="local-display-name" value="${esc(model.localDisplayName)}" autocomplete="off" />
      </label>
      <label class="field"><span>本机地址（10.77.0.1–254）</span>
        <input data-field="creator-ip" placeholder="留空自动使用 10.77.0.1" value="${esc(model.creatorIp)}" autocomplete="off" />
      </label>
      <details class="advanced"><summary>高级</summary>
        <dl class="summary compact">
          <dt>MTU</dt><dd>1160</dd><dt>TUN</dt><dd>p2pnet0</dd>
        </dl>
      </details>
      <div class="actions">${actionButton(primaryAction(model), "primary")}
        ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
      <p class="hint">保存后不能直接改址。保存不会启动网络。</p>
    </section>`;
  }
  if (step === "join") {
    return `<section class="card">
      <h1>加入网络</h1>
      <label class="field"><span>入网凭证</span>
        <textarea data-field="credential" rows="3" spellcheck="false"
          placeholder="p2pjoin1:…" ${model.busy ? "disabled" : ""}>${esc(model.credential)}</textarea>
      </label>
      ${pasteButton()}
      <p id="join-preview" role="status">${esc(previewText())}</p>
      <label class="field"><span>本机显示名（可选）</span>
        <input data-field="local-display-name" value="${esc(model.localDisplayName)}" autocomplete="off" />
      </label>
      <div class="actions">${actionButton(primaryAction(model), "primary")}
        ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
      <p class="hint">本机地址由凭证决定。确认加入后，请复制回执并发回邀请方。</p>
    </section>`;
  }
  return `<section class="card">
    <h1>${model.receipt ? "已保存加入配置" : "网络已创建"}</h1>
    <p>本机地址：${esc(model.snapshot?.config?.virtual_ip ?? "请重新检查配置")}</p>
    ${model.receipt ? `<h2>把回执交给邀请方</h2>
      <pre class="receipt" data-testid="join-receipt">${esc(model.receipt)}</pre>
      <button class="btn secondary" data-action="copy-join-receipt">复制回执</button>
      <p class="hint">复制不代表对方已收到。稍后可在网络设置的“我的加入回执”中再次复制。关闭或刷新应用后无法找回，请先发送。</p>
      <p>等邀请方核对后，启动网络，粘贴对方的连接邀请或从设备行发起连接。</p>` : ""}
    <h2>现在邀请其他设备吗？</h2>
    <p>启动需要 Windows 管理员授权，不会自动发送邀请。</p>
    <div class="actions">${actionButton(primaryAction(model), "primary")}
      ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
  </section>`;
}

function pausedReplyPeer(): string | null {
  if (model.screen.kind !== "add-member" || model.screen.step !== "paste-invite") return null;
  const hint = connectionHint(model.connectionInput);
  return hint?.kind === "reply" && model.paused[hint.peer]?.crossedReply ? hint.peer : null;
}

function currentOutput(): string | null {
  if (model.screen.kind !== "add-member") return null;
  switch (model.screen.step) {
    case "join-credential": return model.oneTimeJoinCredential;
    case "paste-invite": {
      const peer = pausedReplyPeer();
      if (peer) return model.paused[peer].oneTimeReply;
      const hint = connectionHint(model.connectionInput);
      return hint ? model.paused[hint.peer]?.oneTimeInvite ?? null : null;
    }
    case "invite": return model.oneTimeInvite;
    case "reply": return model.oneTimeReply;
    default: return null;
  }
}

function oneTimeCard(
  title: string,
  label: string,
  testId: string,
  nextHint: string,
): string {
  return `<h1>${esc(title)}</h1>
    <p class="muted">请仅发给目标设备，不会写入磁盘。</p>
    <pre class="receipt" data-testid="${esc(testId)}">${esc(currentOutput() ?? "")}</pre>
    <button class="btn secondary" data-action="copy-output">复制${label}</button>
    <p class="hint">${esc(nextHint)}</p>`;
}

function addMemberActions(primaryKind: "primary" | "danger" = "primary"): string {
  return `<div class="actions">${actionButton(primaryAction(model), primaryKind)}
    ${secondaryActions(model)
      .map((action) => actionButton(action, "secondary"))
      .join("")}</div>`;
}

function reservationListHtml(): string {
  const rows = reservationCandidates(model);
  if (rows.length === 0) {
    return `<p class="muted">本机没有活跃预留；请选择“新建预留”。</p>`;
  }
  return `<div class="choice-list">${rows
    .map((row) => {
      const selected =
        model.reservationSelection?.kind === "existing" &&
        model.reservationSelection.assigned === row.assigned;
      const state = row.state === "acknowledged" ? "已接收 · 选择是否发连接邀请"
        : model.reviews[invitationKey(row)] ? "待核对 · 继续核对回执" : "已发放凭证 · 等待对方回执";
      return `<div class="row"><button class="choice ${selected ? "selected" : ""}"
        data-action="select-reservation" data-assigned="${esc(row.assigned)}">
        <strong>${esc(row.assigned)}</strong>
        <span>${state}${row.pending_broadcast ? " · 待广播" : ""}</span>
      </button>${engineRunning(model) && row.epoch ? `<label><input type="checkbox" data-revoke value="${esc(row.assigned)}" />撤销</label>` : ""}</div>`;
    })
    .join("")}</div>
    ${engineRunning(model) ? '<button class="btn danger" data-action="prepare-revoke">撤销勾选的邀请…</button>'
      : '<p class="hint">如需撤销，请先返回主控台启动网络。</p>'}`;
}

/** Preview paragraph for the connection steps (ticket 44: updated in place). */
function connectionPreviewText(): string {
  const hint = connectionHint(model.connectionInput);
  if (!hint || connectionInputIssue(model)) {
    return "";
  }
  return `${hint.peer} 的连接${hint.kind === "invite" ? "邀请" : "应答"}。${hint.kind === "invite" && waitingForReply(model, hint.peer)
    ? "接受后可能替换与该设备的本次邀请，原邀请将失效。若对方已切换，请使用对方的有效应答。" : ""}`;
}

function pasteButton(): string {
  return `<button class="btn secondary" data-action="paste-text" ${model.busy ? "disabled" : ""}>粘贴</button>`;
}

function exchangeField(locked = false): string {
  return `<label class="field"><span>粘贴对方发来的文本，自动识别下一步</span>
    <textarea data-field="exchange" rows="2" spellcheck="false" ${model.busy || locked ? "disabled" : ""}>${esc(model.connectionInput)}</textarea>
    <span role="status" data-exchange-hint>${esc(exchangeHintText())}</span></label>${locked ? "" : pasteButton()}`;
}

function connectionOutput(step: string): string {
  const pausedPeer = pausedReplyPeer();
  if (step === "reply" || pausedPeer) {
    const local = model.snapshot?.config?.virtual_ip;
    const peer = pausedPeer ?? model.pairingPeer;
    const guidance = (model.crossedReply || pausedPeer) && local && peer
      ? Number(local.split(".")[3]) < Number(peer.split(".")[3])
        ? "若双方都接受了邀请，请粘贴对方的应答，由本机提交。若仅本机接受，请把我的应答发给对方提交。"
        : `请把我的应答发给 ${peer}。若双方都接受了邀请，由 ${peer} 提交。`
      : "请复制给对方，由对方提交应答。";
    return currentOutput()
      ? oneTimeCard("我的连接应答", "连接应答", "one-time-reply", guidance)
      : `<p class="hint">正在等待连接应答文本…</p>`;
  }
  if (step === "await-invite") return `<p class="hint">正在生成连接邀请…</p>`;
  if (step === "await-confirmation") return `<p class="hint">应答已提交，正在等待连接。</p>`;
  return currentOutput()
    ? oneTimeCard("我的连接邀请", "连接邀请", "one-time-invite", "发给对方，再在上方粘贴对方的应答。")
    : `<p class="hint">如要发出邀请，请从成员行连接指定设备。</p>`;
}

function addMemberHtml(): string {
  const step = model.screen.kind === "add-member" ? model.screen.step : "method";
  switch (step) {
    case "method":
      return `<section class="card">
        <h1>添加成员</h1>
        ${exchangeField()}
        <div class="role-grid">
          <button class="role ${model.addMemberMethod === "invite" ? "selected" : ""}"
            data-action="add-method-invite">
            <strong>邀请新成员</strong><span>生成入网凭证或继续原邀请</span>
          </button>
          <button class="role ${model.addMemberMethod === "paste_invite" ? "selected" : ""}"
            data-action="add-method-paste">
            <strong>粘贴连接邀请</strong><span>收到连接邀请后，生成应答发回对方</span>
          </button>
        </div>
        ${addMemberActions()}
        <button class="btn ghost" data-action="open-manual-pairing">高级：手动配对</button>
        <p class="hint">手动配对是逃生口，不替代主流程。</p>
      </section>`;
    case "reserve":
      if (model.revocations.length) {
        return `<section class="card"><h1>确认撤销以下本机邀请？</h1>
          ${model.revocations.map(row => `<p>${esc(row.assigned)} · ${row.state === "acknowledged" ? "已接收" : "已发放凭证"}</p>`).join("")}
          <p>将终止关联连接尝试。撤销不代表其他设备已收到变更，也不保证地址可立即安全复用。</p>
          <div class="actions"><button class="btn danger" data-action="confirm-revoke" ${model.busy ? "disabled" : ""}>确认撤销</button>
          <button class="btn secondary" data-action="invitation-manager" ${model.busy ? "disabled" : ""}>返回</button></div></section>`;
      }
      return `<section class="card">
        <h1>网络设置 · 邀请管理</h1>
        ${!model.reservationSelection ? exchangeField() : ""}
        ${model.revocationResults.map(result => `<p>${esc(result)}</p>`).join("")}
        <p class="muted">以下地址由本机未完成的邀请占用。稍后继续不会释放地址。</p>
        ${reservationListHtml()}
        ${selectedReservation(model)?.state === "acknowledged" ? `<h2>已接收 ${esc(selectedReservation(model)!.assigned)} 的回执。</h2><p>现在发连接邀请吗？</p>` : ""}
        <button class="btn secondary ${model.reservationSelection?.kind === "new" ? "selected" : ""}"
          data-action="select-new-reservation">新建预留（分配新地址）</button>
        ${model.reservationSelection?.kind === "new" ? `<label class="field"><span>指定 IP（留空自动分配）</span>
          <input data-field="requested-ip" placeholder="${reservationPreview(model) ?? "提交时检查可用地址"}（以提交为准）" value="${esc(model.requestedIp)}" /></label>` : ""}
        ${addMemberActions()}
        ${
          model.reservationSelection?.kind === "existing" &&
          selectedReservation(model)?.state === "offered"
            ? `<p class="warn">原凭证无法恢复。对方已加入请粘贴其回执，否则可确认撤销后重新邀请。</p>`
            : ""
        }
        ${
          model.snapshot?.reservations_error
            ? `<p class="warn">${esc(model.snapshot.reservations_error.message_zh)}</p>`
            : ""
        }
      </section>`;
    case "await-credential":
      return `<section class="card">
        <h1>正在生成入网凭证…</h1>
        <p class="muted">引擎分配地址并写入预留后会通过事件返回一次性 p2pjoin1: 凭证。</p>
        ${addMemberActions()}
      </section>`;
    case "join-credential":
    case "review-receipt":
    case "await-receipt":
      return `<section class="card">
        <h1>核对加入回执</h1>
        <p class="muted">核对通过即接收回执，不会自动发连接邀请。</p>
        <label class="field"><span>来自 ${esc(model.pairingPeer ?? "对方")} 的加入回执</span>
          <textarea data-field="receipt-input" rows="3" spellcheck="false" ${model.busy ? "disabled" : ""}
            placeholder="p2pack1:…">${esc(model.receiptInput)}</textarea>
        </label>
        ${pasteButton()}
        ${errorBox(model.error)}
        ${addMemberActions()}
        ${model.oneTimeJoinCredential ? oneTimeCard("我的入网凭证", "入网凭证", "one-time-join-credential",
          "请对方粘贴凭证并确认加入，再把回执发给你。") : ""}
        <p class="hint">稍后可在邀请管理继续核对，地址仍保留。</p>
      </section>`;
    case "await-invite":
    case "invite":
    case "await-reply":
    case "paste-invite":
    case "reply":
    case "await-confirmation": {
      return `<section class="card">
        <h1>连接${esc(model.pairingPeer ?? "设备")}</h1>
        ${exchangeField((step === "reply" && !model.crossedReply) || step === "await-confirmation")}
        <p role="status" data-connection-preview>${esc(connectionPreviewText())}</p>
        ${addMemberActions()}
        ${step === "paste-invite" ? Object.keys(model.paused).map(peer =>
          `<button class="btn secondary" data-action="resume-exchange" data-peer="${esc(peer)}" ${model.busy ? "disabled" : ""}>继续与 ${esc(peer)} 连接</button>`).join("") : ""}
        ${connectionOutput(step)}
      </section>`;
    }
    case "manual":
      return `<section class="card">
        <h1>高级：手动配对</h1>
        <p class="muted">逃生口：为已配置成员或已有预留显式生成连接 INVITE。不会分配新地址。</p>
        <label class="field"><span>成员地址</span>
          <input data-field="manual-peer" value="${esc(model.manualPeer)}"
            spellcheck="false" autocomplete="off" placeholder="10.77.0.2" />
        </label>
        ${errorBox(model.error)}
        ${addMemberActions()}
      </section>`;
    case "lost":
      return `<section class="card">
        <h1>一次性文本已丢失</h1>
        <p class="warn">${esc(
          model.lostReason ??
            "事件流曾出现缺口或引擎实例已变化，一次性文本无法恢复。",
        )}</p>
        <p class="muted">应用不会伪造恢复。${lostRecoveryHint(model)}</p>
        <p class="hint">未提交的输入框内容已丢失；取消本次连接保留地址，撤销邀请须另行确认。</p>
        ${addMemberActions()}
      </section>`;
  }
}

/** Version-2 network identity display/rename (ticket 14). */
function networkIdentitySection(): string {
  const snapshot = model.snapshot;
  if (!snapshot) return "";
  const error = snapshot.networks_error;
  if (error) {
    return `<h2>网络身份</h2><p class="warn" role="alert">${esc(error.message_zh)}</p>`;
  }
  const identities = networkIdentities(snapshot);
  const selected = selectedNetworkIdentity(model);
  const issue = identityDraftIssue(model);
  return `<h2>网络身份</h2>
    <p class="hint">每个新版网络有独立稳定标识；改名只改显示名，网络标识与创建者不变。</p>
    ${
      identities.length
        ? `<ul class="identities">${identities.map(identity =>
            `<li class="identity-row">
              <div><strong>${esc(identity.name)}</strong>
                <span>创建者：${esc(identity.creator_device)}</span>
                <code title="创建者标识">${esc(identity.creator_id)}</code></div>
              <button class="btn secondary small" data-action="select-network-identity"
                data-identity="${esc(identity.id)}" ${model.busy ? "disabled" : ""}>编辑</button>
            </li>`).join("")}</ul>`
        : `<p class="muted">还没有新版网络身份。创建后可与当前 config.toml 网络并行保存，互不影响。</p>`
    }
    <button class="btn secondary" data-action="create-network-identity" ${model.busy ? "disabled" : ""}>创建网络身份</button>
    ${
      selected
        ? `<div class="identity-editor">
            <p>创建者：${esc(selected.creator_device)} · <code>${esc(selected.creator_id)}</code></p>
            <label class="field"><span>网络名</span>
              <input data-field="identity-network-name" value="${esc(model.identityNetworkName)}"
                autocomplete="off" ${model.busy ? "disabled" : ""} /></label>
            <label class="field"><span>设备名</span>
              <input data-field="identity-device-name" value="${esc(model.identityDeviceName)}"
                autocomplete="off" ${model.busy ? "disabled" : ""} /></label>
            ${issue ? `<p class="field-error" data-identity-issue>${esc(issue)}</p>`
              : `<p class="field-error" data-identity-issue hidden></p>`}
            <button class="btn primary" data-action="save-network-identity"
              ${model.busy || issue ? "disabled" : ""}>保存网络身份</button>
          </div>`
        : ""
    }`;
}

function editHtml(): string {
  const config = model.snapshot?.config;
  const tools = `<div class="status-row"><h1>网络设置</h1>
    <button class="btn secondary" data-action="invitation-manager" ${model.busy ? "disabled" : ""}>邀请管理</button>
    <button class="btn ghost" data-action="reset-clipboard-permission" ${model.busy ? "disabled" : ""}
      title="只重置 WebView2 保存的粘贴权限，不删除成员备注">重新申请粘贴权限</button></div>
    ${model.receipt ? `<details class="saved-receipt" ${root.querySelector(".saved-receipt[open]") ? "open" : ""}>
      <summary>我的加入回执</summary>
      <p>请发回邀请方。复制不代表对方已接收，关闭或刷新应用后无法找回。</p>
      <pre class="receipt">${esc(model.receipt)}</pre>
      <button class="btn secondary" data-action="copy-join-receipt">复制回执</button>
    </details>` : ""}`;
  if (engineRunning(model)) return `<section class="card settings">${tools}
    <h2>${esc(model.networkName)}</h2>
    <p>${esc(model.localDisplayName || "未命名设备")} · ${esc(config?.virtual_ip ?? "")}</p>
    ${model.personalNote ? `<p>${esc(model.personalNote)}</p>` : ""}
    <p class="muted">停止网络后可修改设备名、备注和网络信息。</p>
    <button class="btn primary" data-action="cancel-edit">返回主控台</button>
  </section>`;
  return `<section class="card settings">${tools}
    <label class="field"><span>网络名（${config?.role === "creator" ? "仅修改本机配置，不同步" : "只有本机创建的网络可改名"}）</span>
      <input data-field="network-name" value="${esc(model.networkName)}" ${config?.role === "creator" ? "" : "readonly"} />
    </label>
    <p>本机地址：${esc(config?.virtual_ip ?? "")}（只读）</p>
    <label class="field"><span>本机设备名（连接时可见）</span>
      <input data-field="local-display-name" value="${esc(model.localDisplayName)}" autocomplete="off" />
    </label>
    <label class="field"><span>个人备注（仅本机可见）</span>
      <input data-field="personal-note" value="${esc(model.personalNote)}" autocomplete="off" />
    </label>
    ${config?.peers?.length ? `<h2>设备备注</h2>
      <p class="hint">仅保存在本机，按当前网络的成员地址显示，不用于确认设备身份。</p>
      ${config.peers.map(({ ip, label }) => `<label class="field"><span>${esc(ip)} ${esc(label ?? "")}</span>
        <input data-field="member-note" data-peer="${esc(ip)}" maxlength="64" autocomplete="off"
          value="${esc(model.memberNotes?.[ip] ?? "")}" /></label>`).join("")}` : ""}
    ${networkIdentitySection()}
    <div class="actions">${actionButton(primaryAction(model), "primary")}
      ${actionButton(secondaryActions(model)[0]!, "secondary")}
      <button class="btn ghost" data-action="open-delete" ${model.busy ? "disabled" : ""}>删除配置</button></div>
  </section>`;
}

function deleteHtml(): string {
  const configPath = model.snapshot?.data_dir
    ? `${model.snapshot.data_dir}\\config.toml`
    : "config.toml";
  return `<section class="card">
    <h1>删除配置</h1>
    <p>将删除 <code>${esc(configPath)}</code>，并回到“尚未配置”。</p>
    <p class="warn"><strong>reservations.toml 会保留</strong>；日志不受影响。</p>
    <label class="check">
      <input type="checkbox" data-action="toggle-delete-confirm" ${
        model.deleteConfirmed ? "checked" : ""
      } />
      <span>我了解将删除 config.toml，预留文件保留。</span>
    </label>
    <div class="actions">${actionButton(primaryAction(model), "danger")}
      ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
  </section>`;
}

function diagnosticsOverlay(): string {
  if (!model.diagnosticsOpen) {
    return "";
  }
  const data = model.diagnostics;
  const engine = data?.engine ?? stoppedEngineForDisplay();
  const status = engine.status;
  const rows = data
    ? [
        ["版本", data.version],
        ["阶段", data.phase],
        ["数据目录", data.data_dir ?? "未确认"],
        ["配置文件", data.config_path ?? "—"],
        ["预留文件", `${data.reservations_path ?? "—"}${data.reservations_present ? "" : "（不存在）"}`],
        ["日志目录", data.log_dir],
        ["本机显示名", data.local_display_name ?? "未设置"],
        ["引擎阶段", engine.phase],
        ["引擎退出码", engine.exit_code?.toString() ?? "—"],
        ["引擎 PID", engine.engine_pid?.toString() ?? "—"],
        ["引擎版本", engine.engine_version ?? "—"],
        ["实例 ID", engine.instance_id ?? "—"],
        ["事件序号", engine.event_seq ?? "—"],
        ["TUN / MTU", data.config ? `${data.config.tun_name} / ${data.config.mtu}` : "—"],
        ["丢弃（未知地址/离线/无效）", status
          ? `${status.drop_unknown_address} / ${status.drop_peer_offline} / ${status.drop_invalid}`
          : "—"],
        ["引擎错误", engine.message?.message_zh ?? "—"],
        ["错误码", engine.message?.code ?? "—"],
        [
          "配置摘要",
          data.config
            ? `${data.config.network_name} / ${data.config.virtual_ip} / ${data.config.peer_count} 个成员`
            : data.config_error?.message_zh ?? "—",
        ],
      ]
        .map(
          ([key, value]) =>
            `<dt>${esc(key!)}</dt><dd>${esc(value!)}</dd>`,
        )
        .join("")
    : `<p class="muted">正在读取诊断信息…</p>`;
  const peers = status?.peers.length
    ? `<h3>成员状态</h3><div class="peer-table">${status.peers
        .map(
          (row) => `<div class="peer-row">
            <div class="peer-main"><strong>${esc(row.ip)}</strong>
              <span class="badge">${esc(peerStateLabel(row.state))}</span></div>
            <div class="peer-detail">RTT ${
              row.rtt_ms === null ? "—" : `${row.rtt_ms} ms`
            } · 收/发 ${esc(String(row.received_packets))}/${esc(String(row.sent_packets))} 包 · 丢弃 ${esc(String(row.drop_total))} · 有效 MTU ${row.effective_mtu}</div>
            ${row.last_failure ? `<div>${esc(row.last_failure.code)}：${esc(row.last_failure.message_zh)}</div>` : ""}
          </div>`,
        )
        .join("")}</div>`
    : "";
  const reservations =
    data && (data.local_reservations.length > 0 || data.reservations_error)
      ? `<h3>预留摘要（本机）</h3>
         ${
           data.reservations_error
             ? `<p class="warn">${esc(data.reservations_error.message_zh)}</p>`
             : `<dl class="summary compact">${data.local_reservations
                 .map(
                   (row) =>
                     `<dt>${esc(row.assigned)}</dt><dd>${esc(row.state)} · ${
                       row.pending_broadcast ? "待广播" : "已持久化"
                     }</dd>`,
                 )
                 .join("")}</dl>`
         }`
      : "";
  const clearEnabled = data?.reservations_present && engine.phase === "stopped";
  const clearReason = !data?.reservations_present
    ? "没有遗留预留文件"
    : engine.phase !== "stopped"
      ? "请先停止网络再清理预留"
      : null;
  return `<div class="overlay" role="dialog" aria-label="诊断">
    <div class="overlay-card">
      <header class="status-row"><h2>诊断（只读）</h2>
        <button class="btn ghost" data-action="toggle-diagnostics">关闭</button></header>
      <dl class="summary compact">${rows}</dl>
      ${peers}
      ${reservations}
      ${data?.engine_log_tail
        ? `<h3>引擎日志（只读尾部）</h3><pre class="receipt log-tail">${esc(
            data.engine_log_tail,
          )}</pre>`
        : `<p class="hint">暂无引擎日志。</p>`}
      <div class="actions">
        <button class="btn secondary" data-action="export-diagnostics">导出诊断包…</button>
        <div class="action" data-action-wrap="open-clear-reservations">
          <button class="btn danger" data-action="open-clear-reservations" ${
            clearEnabled ? "" : "disabled"
          }>清理遗留预留文件…</button>
          ${
            clearReason
              ? `<span class="reason" data-reason="open-clear-reservations">${esc(clearReason)}</span>`
              : ""
          }
        </div>
      </div>
      <p class="hint">诊断包只含脱敏配置、脱敏预留摘要、GUI/引擎日志与 OS 信息；不含 INVITE/REPLY、p2pjoin1:/p2pack1:、nonce、密钥或公网地址。</p>
    </div>
  </div>`;
}

function stoppedEngineForDisplay(): EngineView {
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

function clearReservationsModal(): string {
  if (!model.clearReservationsConfirm) {
    return "";
  }
  return `<div class="modal-backdrop" role="dialog" aria-modal="true">
    <div class="modal">
      <h2>清理遗留 reservations.toml？</h2>
      <p class="muted">将删除 <code>${esc(
        model.diagnostics?.reservations_path ?? "reservations.toml",
      )}</code>。这会移除所有本地预留与待广播状态；config.toml、日志与其他文件不受影响。此操作不可撤销。</p>
      <div class="actions">
        <button class="btn danger" data-action="clear-reservations-confirm">清理预留文件</button>
        <button class="btn secondary" data-action="clear-reservations-cancel">取消</button>
      </div>
    </div>
  </div>`;
}

function lostRecoveryHint(model: Model): string {
  switch (model.lostRecovery) {
    case "regenerate_invite":
      return "可按同一预留重新生成连接邀请，不重新分配地址。";
    case "re_paste_invite":
      return "请重新粘贴邀请方的连接邀请以生成新的应答；本机地址不会改变。";
    case "cancel_reservation_reinvite":
      return "原凭证无法恢复；对方已加入可在邀请管理粘贴回执，否则可确认撤销后重新邀请（需要引擎运行）。";
    case "re_paste_receipt":
      return "请重新粘贴对方的 p2pack1: 回执以完成预留确认。";
    default:
      return "请返回主控台重新开始。";
  }
}

function closeModal(): string {
  if (!model.closeConfirmOpen) {
    return "";
  }
  const label =
    model.closeConfirmKind === "wizard"
      ? "丢弃并退出"
      : model.closeConfirmKind === "engine_error"
        ? "仍要退出"
        : "停止网络并退出";
  return `<div class="modal-backdrop" role="dialog" aria-modal="true">
    <div class="modal">
      <h2>${esc(model.closeConfirmTitle)}</h2>
      <p class="muted">${esc(model.closeConfirmMessage)}</p>
      <div class="actions">
        <button class="btn danger" data-action="close-confirm-yes">${esc(label)}</button>
        <button class="btn secondary" data-action="close-confirm-no">取消</button>
      </div>
    </div>
  </div>`;
}

function stopModal(): string {
  if (!model.stopConfirmOpen) {
    return "";
  }
  return `<div class="modal-backdrop" role="dialog" aria-modal="true">
    <div class="modal">
      <h2>停止网络？</h2>
      <p class="muted">将断开所有成员、删除虚拟网卡与 10.77.0.0/24 路由；默认路由与 DNS 不受影响。</p>
      <div class="actions">
        <button class="btn danger" data-action="stop-confirm-yes">停止网络</button>
        <button class="btn secondary" data-action="stop-confirm-no">取消</button>
      </div>
    </div>
  </div>`;
}

function disconnectModal(): string {
  const row = peerRows(model).find(peer => peer.ip === model.disconnectConfirmPeer);
  if (!row) return "";
  const label = disconnectLabel(row);
  return `<div class="modal-backdrop" role="dialog" aria-modal="true">
    <div class="modal">
      <h2>${label} ${esc(row.ip)}？</h2>
      <p class="muted">只关闭这个成员的会话；其他成员、引擎与虚拟网卡不受影响。地址与预留保持不变。</p>
      <div class="actions">
        <button class="btn danger" data-action="disconnect-peer-confirm">${label}</button>
        <button class="btn secondary" data-action="disconnect-peer-cancel">取消</button>
      </div>
    </div>
  </div>`;
}

function disconnectAllModal(): string {
  if (!model.disconnectAllConfirm) {
    return "";
  }
  return `<div class="modal-backdrop" role="dialog" aria-modal="true">
    <div class="modal">
      <h2>断开全部成员？</h2>
      <p class="muted">只关闭所有成员会话；引擎与 TUN 继续运行，地址与预留保持不变。停止网络才会清理虚拟网卡与路由。</p>
      <div class="actions">
        <button class="btn danger" data-action="disconnect-all-confirm">断开全部</button>
        <button class="btn secondary" data-action="disconnect-all-cancel">取消</button>
      </div>
    </div>
  </div>`;
}

function syncActions(): void {
  const actions = [primaryAction(model), ...secondaryActions(model)];
  for (const action of actions) {
    const button = root.querySelector<HTMLButtonElement>(
      `[data-action="${action.id}"]`,
    );
    if (button) {
      button.disabled = !action.enabled;
      button.title = action.reason ?? "";
    }
    const reason = root.querySelector<HTMLElement>(
      `[data-reason="${action.id}"]`,
    );
    if (reason) {
      reason.textContent = action.reason ?? "";
    } else if (action.reason) {
      const wrap = root.querySelector<HTMLElement>(
        `[data-action-wrap="${action.id}"]`,
      );
      if (wrap && !wrap.querySelector(".reason")) {
        const span = document.createElement("span");
        span.className = "reason";
        span.dataset.reason = action.id;
        span.textContent = action.reason;
        wrap.appendChild(span);
      }
    }
  }
}

async function syncWizardDirty(): Promise<void> {
  try {
    await api.setWizardDirty(wizardDirty(model));
  } catch {
    // The close guard is best-effort if the IPC layer is unavailable.
  }
}

function toUiError(error: unknown): UiError {
  if (
    typeof error === "object" &&
    error !== null &&
    "code" in error &&
    "message_zh" in error
  ) {
    return error as UiError;
  }
  return {
    code: "gui.frontend_error",
    category: "gui",
    message_zh: "操作失败",
    detail: String(error),
  };
}

async function withBusy(task: () => Promise<void>): Promise<void> {
  model = setBusy(setError(model, null), true);
  render();
  try {
    await task();
  } finally {
    model = setBusy(model, false);
    render();
  }
}

async function runPairing(
  request: () => Promise<PairingCommandResponse>,
  onSuccess?: (response: PairingCommandResponse) => void,
  fallback?: "reserve" | "manual",
  originalPeer?: string | null,
): Promise<void> {
  const attempt = Symbol();
  model = { ...model, busy: true, error: null, pendingPairing: attempt };
  render();
  try {
    const response = await request();
    if (model.pendingPairing !== attempt) return;
    if (!response.offline && response.view.instance_id !== model.snapshot?.engine.instance_id) return;
    model = applyPairingResponse(model, response);
    if (model.pendingPairing !== attempt) {
      render();
      return;
    }
    if (!response.error) onSuccess?.(response);
  } catch (error) {
    if (model.pendingPairing !== attempt) return;
    model = setError(model, toUiError(error));
  } finally {
    if (model.pendingPairing === attempt) {
      if (model.error && model.screen.kind === "add-member" &&
          ["await-invite", "await-credential"].includes(model.screen.step)) {
        model = fallback ? { ...model, screen: { kind: "add-member", step: fallback } }
          : setError(finishAddMember(model), model.error);
      }
      model = { ...model, busy: false, pendingPairing: undefined, pendingJoin: undefined,
        pairingPeer: model.error && originalPeer !== undefined ? originalPeer : model.pairingPeer };
      render();
    }
  }
}

async function refresh(): Promise<void> {
  model = hydrate(await api.state());
}

let refreshTimer: number | undefined;
let refreshGeneration = 0;

function invalidateEngineStatus(): void {
  refreshGeneration++;
  const engine = model.snapshot?.engine;
  if (engine) {
    model = applyEngineView(model, { ...engine, instance_id: null, event_seq: null, status: null });
  }
}

/** Coalesce status re-queries after events that change peers/reservations. */
function scheduleEngineRefresh(): void {
  if (refreshTimer !== undefined) {
    return;
  }
  refreshTimer = window.setTimeout(async () => {
    refreshTimer = undefined;
    const generation = refreshGeneration;
    try {
      const view = await api.refreshEngineStatus();
      if (generation !== refreshGeneration) return;
      model = applyEngineView(model, view);
      render();
    } catch {
      // The next event or command will retry; never fake fresh statistics.
    }
  }, 120);
}

function eventChangesStatus(event: unknown): boolean {
  if (!event || typeof event !== "object") {
    return false;
  }
  const record = event as Record<string, unknown>;
  return [
    "PeerState",
    "PeerFailure",
    "PeerLeft",
    "LinkStats",
    "ReservationState",
    "ReservationConflict",
  ].some((key) => key in record);
}

function applyPairingResponse(
  model: Model,
  response: {
    view: EngineView;
    error: UiError | null;
    retryable: boolean;
    offline?: boolean;
    snapshot?: AppSnapshot | null;
  },
): Model {
  if (!response.offline && response.view.instance_id !== model.snapshot?.engine.instance_id) {
    return model;
  }
  let next = response.snapshot
    ? { ...model, snapshot: response.snapshot }
    : model;
  next = applyEngineView(next, response.view);
  if (response.error) {
    next = setError(next, response.error);
  }
  return next;
}

async function interrupt(peer: string | null): Promise<void> {
  const origin = model.snapshot?.engine;
  if (!origin) return;
  let view: EngineView | null = null;
  try {
    if (peer) {
      const response = await api.cancelMemberPairing(peer);
      if (!response.error) view = response.view;
    } else {
      view = await api.stopNetwork();
    }
  } catch {
    view = null;
  }
  model = interruptionResult(model, origin, peer, view);
}

async function cancelLostAttempt(peer: string): Promise<boolean> {
  const engine = model.snapshot?.engine;
  const status = engine?.status;
  if (!status?.peers.some((row) => row.ip === peer && row.actions.includes("cancel_pairing")) &&
      !status?.reservations.some((row) => row.assigned === peer &&
        (row.session === "pairing" || row.session === "connecting"))) {
    return true;
  }
  const cancelled = await api.cancelMemberPairing(peer);
  if (engine?.instance_id !== model.snapshot?.engine.instance_id) return false;
  model = applyPairingResponse(model, cancelled);
  return !cancelled.error;
}

let pasteGeneration = 0;

async function handleAction(id: string, element: HTMLElement): Promise<void> {
  const generation = ++pasteGeneration;
  switch (id) {
    case "paste-text": {
      if (model.busy) return;
      const screen = model.screen;
      const current = () => generation === pasteGeneration && screen === model.screen && !model.busy;
      let text: string;
      try {
        text = (await navigator.clipboard.readText()).trim();
      } catch {
        text = "";
      }
      if (!current()) break;
      if (!text) {
        model = setNotice(model, "未读取到剪贴板文本，请手动输入或按 Ctrl+V 粘贴。");
        render();
        break;
      }
      model = setNotice(model, null);
      if (screen.kind === "wizard" && screen.step === "join") {
        model = updateCredential(model, text);
        render();
        void previewCredential(text);
      } else if (screen.kind === "add-member") {
        if (["join-credential", "review-receipt", "await-receipt"].includes(screen.step)) {
          model = setReceiptInput(model, text);
          render();
        } else {
          updateExchange(text);
        }
      }
      break;
    }
    case "change-directory":
      model = { ...model, screen: { kind: "data-dir" } };
      render();
      break;
    case "confirm-data-dir":
      await withBusy(async () => {
        const snapshot = await api.confirmDataDir(model.dataDirInput);
        model = hydrate(snapshot);
      });
      break;
    case "browse-data-dir": {
      const picked = await api.pickDirectory(model.dataDirInput);
      if (picked) {
        model = setDataDirInput(setDataDirError(model, null), picked);
        render();
      }
      break;
    }
    case "quit-app":
      await api.quit();
      break;
    case "start-wizard":
      model = startWizard(model);
      render();
      break;
    case "role-create":
      model = chooseRole(model, "create");
      render();
      break;
    case "role-join":
      model = chooseRole(model, "join");
      render();
      break;
    case "cancel-wizard":
      model = cancelWizard(model);
      render();
      break;
    case "complete-create":
      if (!primaryAction(model).enabled) return;
      await withBusy(async () => {
        const snapshot = await api.createNetwork(
          model.networkName,
          model.localDisplayName,
          model.creatorIp.trim(),
        );
        model = receiptStep(hydrate(snapshot), null);
      });
      break;
    case "complete-join":
      if (!model.preview || !primaryAction(model).enabled) return;
      await withBusy(async () => {
        const outcome = await api.joinNetwork(
          model.credential,
          model.localDisplayName,
        );
        model = receiptStep(hydrate(outcome.snapshot), outcome.receipt);
      });
      break;
    case "copy-output": {
      const text = currentOutput();
      if (!text) break;
      try {
        await navigator.clipboard.writeText(text);
        if (currentOutput() === text) successNotice("已复制，请发给对方。");
      } catch {
        if (currentOutput() === text) {
          model = setNotice(model, "无法写入剪贴板，请选中文本手动复制，或重试。");
          render();
        }
      }
      break;
    }
    case "copy-join-receipt":
      await copyJoinReceipt(model, text => navigator.clipboard.writeText(text), update => {
        const next = update(model);
        if (next === model) return;
        model = next;
        scheduledSuccess = model.successToken;
        render();
      });
      break;
    case "manage-invites":
    case "invitation-manager":
      if (!model.busy) {
        model = invitationManager(model);
        render();
      }
      break;
    case "finish-receipt":
      if (model.snapshot) model = finishReceipt(model, model.snapshot);
      render();
      break;
    case "open-edit":
      if (model.busy || !model.snapshot) break;
      model = { ...openEdit(model), memberNotes: memberNotes(model.snapshot) };
      render();
      break;
    case "select-network-identity":
      if (model.busy) break;
      model = selectNetworkIdentity(model, element.dataset.identity ?? "");
      render();
      break;
    case "create-network-identity":
      if (model.busy) break;
      await withBusy(async () => {
        const created = await api.createNetworkIdentity();
        model = applyNetworkIdentity(model, created);
        successNotice("已创建网络身份");
      });
      break;
    case "save-network-identity":
      if (model.busy || !model.identityId || identityDraftIssue(model)) break;
      await withBusy(async () => {
        const identityId = model.identityId;
        if (!identityId) return;
        const renamed = await api.renameNetworkIdentity(
          identityId,
          model.identityNetworkName,
          model.identityDeviceName,
        );
        model = applyNetworkIdentity(model, renamed);
        successNotice("网络身份已保存");
      });
      break;
    case "open-delete":
      model = openDelete(model);
      render();
      break;
    case "cancel-edit":
    case "cancel-delete":
      await withBusy(async () => {
        model = finishAddMember(model, await api.state());
      });
      break;
    case "save-edit":
      if (model.screen.kind !== "edit" || engineRunning(model) || !primaryAction(model).enabled) break;
      await withBusy(async () => {
        const notes = model.memberNotes;
        const snapshot = await api.saveSettings(model.networkName, model.localDisplayName, model.personalNote);
        const existing = memberNotes(snapshot);
        if (notes && Object.entries(notes).some(([peer, note]) => note !== existing[peer])) {
          try {
            localStorage.setItem(notesKey(snapshot), JSON.stringify(notes));
          } catch {
            model = setError({ ...model, snapshot }, { code: "gui.notes", category: "gui",
              message_zh: "网络设置已保存，但成员备注写入失败。请检查本机存储后重试。" });
            return;
          }
        }
        model = finishAddMember(model, snapshot);
        successNotice("网络设置已保存");
      });
      break;
    case "toggle-delete-confirm":
      model = setDeleteConfirmed(
        model,
        (element as HTMLInputElement).checked,
      );
      syncActions();
      break;
    case "confirm-delete":
      await withBusy(async () => {
        const previous = model.snapshot;
        const snapshot = await api.deleteConfig();
        model = hydrate(snapshot);
        if (previous?.config && !snapshot.config) localStorage.removeItem(notesKey(previous));
      });
      break;
    case "toggle-diagnostics": {
      if (model.screen.kind === "recovering") {
        break;
      }
      if (!model.diagnosticsOpen) {
        try {
          const data = await api.diagnostics();
          model = setDiagnostics(model, data);
        } catch (error) {
          model = setError(model, toUiError(error));
        }
      }
      model = toggleDiagnostics(model);
      render();
      break;
    }
    case "export-diagnostics":
      await withBusy(async () => {
        const picked = await api.pickDiagnosticsPath();
        if (!picked) {
          return;
        }
        const report = await api.exportDiagnostics(picked);
        successNotice(`诊断包已导出（${report.entries} 个文件）`);
      });
      break;
    case "open-clear-reservations":
      model = setClearReservationsConfirm(model, true);
      render();
      break;
    case "reset-clipboard-permission":
      await withBusy(async () => {
        const outcome = await api.resetClipboardPermission();
        if (outcome === "Reset") {
          successNotice("已重置粘贴权限，成员备注未受影响；下次粘贴即可恢复，无需卸载重装。");
        } else {
          model = setNotice(model, "当前平台没有 WebView 级粘贴权限记录，无需重置。");
          render();
        }
      });
      break;
    case "clear-reservations-cancel":
      model = setClearReservationsConfirm(model, false);
      render();
      break;
    case "clear-reservations-confirm":
      await withBusy(async () => {
        model = setClearReservationsConfirm(model, false);
        const snapshot = await api.clearReservations();
        model = finishAddMember(model, snapshot);
        const data = await api.diagnostics();
        model = setDiagnostics(model, data);
        successNotice("已清理遗留邀请，网络配置与日志未受影响。");
      });
      break;
    case "invite-after-save":
      model = beginSavedInvite(model);
      await withBusy(async () => {
        try {
          const view = await api.startNetwork();
          if (model.inviteAfterStart) model = applyEngineView(model, view);
        } catch (error) {
          model = { ...model, inviteAfterStart: false };
          throw error;
        }
      });
      break;
    case "check-engine": {
      const check = model.error?.check;
      await withBusy(async () => {
        const generation = refreshGeneration;
        const origin = model.snapshot?.engine;
        try {
          const view = origin?.phase === "running"
            ? await api.recoverSession() : (await api.state()).engine;
          if (generation === refreshGeneration || (origin?.phase === "running" &&
              model.snapshot?.engine.phase === "running" && origin.instance_id === model.snapshot.engine.instance_id)) {
            model = checkResult(model, view, check);
          }
        } catch (error) {
          if (origin && check) model = interruptionResult(model, origin, check.peer, null);
          else if (generation === refreshGeneration) model = setError(model, toUiError(error));
        }
      });
      break;
    }
    case "start-network":
      await withBusy(async () => {
        const view = await api.startNetwork();
        model = applyEngineView(model, view);
      });
      break;
    case "invite-device":
    case "add-member-offline":
      if (model.busy) break;
      model = selectNewReservation(invitationManager(model));
      // The user asked for a new reservation: focus its address field after the
      // rebuild so they can type the IP immediately (ticket 44).
      pendingReservationFocus = true;
      render();
      break;
    case "add-member":
    case "paste-connection":
      if (model.busy) break;
      model = continueAddMember(chooseAddMemberMethod(startAddMember(model), "paste_invite"));
      render();
      break;
    case "add-method-invite":
      model = chooseAddMemberMethod(model, "invite");
      render();
      break;
    case "add-method-paste":
      model = chooseAddMemberMethod(model, "paste_invite");
      render();
      break;
    case "add-member-continue":
      model = continueAddMember(model);
      render();
      break;
    case "select-reservation":
      model = selectReservation(model, element.dataset.assigned ?? "");
      render();
      break;
    case "select-new-reservation":
      model = selectNewReservation(model);
      // Explicit "new reservation" choice: focus the address field next (ticket 44).
      pendingReservationFocus = true;
      render();
      break;
    case "reserve-new": {
      if (model.busy || !primaryAction(model).enabled) break;
      model = awaitCredential(model);
      const mode = reservationCandidates(model).length === 0 ? "bare" : "new";
      const ip = model.requestedIp.trim();
      await runPairing(() => api.reserveMember(ip ? `at:${ip}` : mode), response => {
        if (response.offline && response.credential && response.assigned) {
          model = enterJoinCredential(
            model,
            response.assigned,
            response.credential,
          );
          successNotice("离线预留已保存，启动网络后待广播");
        }
      }, "reserve");
      break;
    }
    case "paste-receipt":
      model = receiptStepForAddMember(model);
      render();
      break;
    case "create-connection-invite":
    case "regenerate-invite": {
      const peer =
        model.pairingPeer ??
        recoveryPeer(model);
      if (!peer) {
        break;
      }
      if (id === "regenerate-invite") {
        let cancelled = false;
        await withBusy(async () => { cancelled = await cancelLostAttempt(peer); });
        if (!cancelled) return;
      }
      model = awaitInvite(clearLostState(model), peer);
      await runPairing(() => api.createMemberInvite(peer), undefined, "reserve");
      break;
    }
    case "re-paste-invite":
      await withBusy(async () => {
        if (model.pairingPeer && !(await cancelLostAttempt(model.pairingPeer))) return;
        model = {
          ...clearLostState(model),
          screen: { kind: "add-member", step: "paste-invite" },
          pairingPeer: null,
          connectionInput: "",
          error: null,
        };
      });
      break;
    case "re-paste-receipt":
      model = {
        ...clearLostState(model),
        screen: { kind: "add-member", step: "await-receipt" },
        error: null,
      };
      render();
      break;
    case "cancel-reservation-reinvite":
    case "prepare-revoke": {
      const peers = id === "prepare-revoke"
        ? Array.from(root.querySelectorAll<HTMLInputElement>("[data-revoke]:checked"), input => input.value)
        : [recoveryPeer(model) ?? ""];
      model = prepareRevocations(model, peers);
      if (!model.revocations.length) model = setNotice(model, "请先勾选要撤销的本机邀请");
      render();
      break;
    }
    case "confirm-revoke":
      if (!model.busy) await withBusy(() => confirmRevocations(() => model, next => { model = next; }, api.cancelMemberReservation));
      break;
    case "cancel-invitation-attempt": {
      const row = selectedReservation(model);
      if (!row || model.busy) break;
      await withBusy(() => interrupt(row.assigned));
      break;
    }
    case "review-receipt":
      if (id !== primaryAction(model).id || model.busy) break;
      await processReceipt(() => model, next => { model = next; render(); }, api);
      if (selectedReservation(model)?.state === "acknowledged" && !model.error) {
        successNotice("回执已接收");
      }
      break;
    case "submit-reply":
    case "generate-reply": {
      const text = model.connectionInput.trim();
      const hint = connectionHint(text);
      if (!hint || primaryAction(model).id !== id || !primaryAction(model).enabled) break;
      const { peer } = hint;
      if (pausedReplyPeer() === peer) model = { ...resumeExchange(model, peer), connectionInput: text };
      const original = model.pairingPeer;
      const crossed = id === "generate-reply" && waitingForReply(model, peer);
      model = { ...model, pairingPeer: peer, pendingJoin: id === "generate-reply" ? { peer } : undefined };
      await runPairing(() => id === "submit-reply" ? api.submitMemberReply(peer, text) : api.joinMemberInvite(text), () => {
        model = forgetExchange(model, peer);
        if (id === "submit-reply") {
          model = replySent({ ...model, connectionInput: "", oneTimeInvite: null });
        } else {
          model = enterReply(model, peer, model.pendingJoin?.reply ?? null, crossed);
        }
      }, undefined, original);
      break;
    }
    case "cancel-add-member": {
      const peer = model.pairingPeer;
      model = { ...model, pendingPairing: undefined, pendingJoin: undefined };
      await withBusy(async () => {
        if (peer && model.snapshot?.engine.phase === "running") await interrupt(peer);
        else model = cancelAddMember(model);
      });
      break;
    }
    case "finish-add-member":
      if (model.busy) break;
      model = pauseExchange(model);
      render();
      break;
    case "resume-exchange":
      model = resumeExchange(model, element.dataset.peer ?? "");
      render();
      break;
    case "open-manual-pairing":
      model = openManualPairing(model);
      render();
      break;
    case "back-to-method":
      model = backToMethod(model);
      render();
      break;
    case "create-manual-invite": {
      const peer = model.manualPeer.trim();
      model = awaitInvite(model, peer);
      await runPairing(() => api.createMemberInvite(peer), undefined, "manual");
      break;
    }
    case "row-action": {
      const peer = element.dataset.peer ?? "";
      const rowAction = element.dataset.rowAction;
      if (model.screen.kind !== "running" || pendingRows.has(rowKey(peer)) ||
          !peerRows(model).some(row => row.ip === peer && row.actions.some(action => action === rowAction))) {
        break;
      }
      if (rowAction === "disconnect") {
        model = setDisconnectConfirmPeer(model, peer);
        render();
      } else if (rowAction === "reprime") {
        if (model.busy) break;
        model = awaitInvite({ ...startAddMember(model), addMemberMethod: "connect" }, peer);
        await runPairing(() => api.createMemberInvite(peer));
      } else if (rowAction === "cancel_pairing") {
        await runRowAction(peer, () => interrupt(peer));
      }
      break;
    }
    case "disconnect-peer-cancel":
      model = setDisconnectConfirmPeer(model, null);
      render();
      break;
    case "disconnect-peer-confirm": {
      const peer = model.disconnectConfirmPeer;
      model = setDisconnectConfirmPeer(model, null);
      if (!peer || !peerRows(model).some(row => row.ip === peer && row.actions.includes("disconnect"))) break;
      await runRowAction(peer, async () => {
        const response = await api.disconnectPeer(peer);
        model = applyPairingResponse(model, response);
      });
      break;
    }
    case "disconnect-all":
      model = setDisconnectAllConfirm(model, true);
      render();
      break;
    case "disconnect-all-cancel":
      model = setDisconnectAllConfirm(model, false);
      render();
      break;
    case "disconnect-all-confirm":
      model = setDisconnectAllConfirm(model, false);
      await withBusy(async () => {
        const response = await api.disconnectAllPeers();
        model = applyPairingResponse(model, response);
      });
      break;
    case "show-engine-error":
    case "toggle-engine-error":
      try {
        const data = await api.diagnostics();
        model = setDiagnostics(model, data);
      } catch (error) {
        model = setError(model, toUiError(error));
      }
      model = { ...model, diagnosticsOpen: true };
      render();
      break;
    case "dismiss-engine-notice":
      await withBusy(async () => {
        const view = await api.dismissEngineNotice();
        model = applyEngineView(model, view);
      });
      break;
    case "stop-network":
      model = setStopConfirmOpen(model, true);
      render();
      break;
    case "stop-confirm-no":
      model = setStopConfirmOpen(model, false);
      render();
      break;
    case "stop-confirm-yes":
      if (model.screen.kind === "add-member") model = finishAddMember(model);
      await withBusy(async () => {
        model = setStopConfirmOpen(model, false);
        await interrupt(null);
      });
      break;
    case "close-confirm-yes":
      await api.confirmClose();
      break;
    case "close-confirm-no":
      model = setCloseConfirmOpen(model, false);
      render();
      break;
    default:
      break;
  }
}

function previewText(): string {
  const preview = model.preview;
  return preview ? `邀请方：${preview.inviter} · 分配给本机：${preview.assigned}。请与邀请方核对。` : "";
}

async function previewCredential(text: string): Promise<void> {
  const output = root.querySelector("#join-preview");
  if (output) output.textContent = "";
  if (joinCredentialIssue(text)) return;
  try {
    const preview = await api.previewJoin(text);
    model = acceptPreview(model, text, preview);
    const current = root.querySelector("#join-preview");
    if (current) current.textContent = previewText();
    syncActions();
  } catch (error) {
    if (model.credential === text) {
      model = setError(model, toUiError(error));
      render();
    }
  }
}

function receiptHeader(text: string): string | null {
  if (!/^p2pack1:[\w-]{26}$/.test(text)) return null;
  const payload = atob(text.slice("p2pack1:".length).replace(/-/g, "+").replace(/_/g, "/"));
  return payload.charCodeAt(0) === 1 ? payload : null;
}

/**
 * Classify pasted connection/receipt text without touching state. Returns a
 * hint to show, or `null` when the text is complete and should be dispatched
 * (`p2pnet1:` connection text or a well-formed `p2pack1:` receipt).
 */
function exchangeHintFor(text: string): string | null {
  if (!text || model.busy) return null;
  if (text.startsWith("p2pjoin1:")) return "这是入网凭证。本机已有配置，请让对方发送连接邀请。";
  if (connectionHint(text)) return null;
  if (text.startsWith("p2pack1:")) {
    const header = receiptHeader(text);
    if (!header) return "回执不完整，请重新复制。";
    const peer = `10.77.0.${header.charCodeAt(2)}`;
    const row = reservationCandidates(model).find(item => item.assigned === peer);
    if (!row || row.inviter !== `10.77.0.${header.charCodeAt(1)}`) {
      return "未找到对应的本机邀请，请核对回执。";
    }
    const selected = selectReservation(invitationManager(model), peer);
    if (selected.receiptInput && selected.receiptInput !== text) {
      return "与待核对的回执不同。请打开原邀请核实，原回执已保留。";
    }
    if (row.state === "acknowledged") return "此地址的回执已接收，请打开原邀请继续连接。";
    return null;
  }
  return "无法识别，请重新复制完整文本。";
}

/** Dispatch complete pasted text (connection invite/reply or a receipt). */
function routeExchange(text: string): string {
  const hint = exchangeHintFor(text);
  if (hint !== null) return hint;
  if (connectionHint(text)) {
    const join = continueAddMember(chooseAddMemberMethod(startAddMember(model), "paste_invite"));
    model = { ...join, connectionInput: text };
    render();
    return "";
  }
  const header = receiptHeader(text)!;
  const peer = `10.77.0.${header.charCodeAt(2)}`;
  const selected = selectReservation(invitationManager(model), peer);
  if (selected.receiptInput) {
    model = selected;
    render();
  } else {
    model = setReceiptInput(receiptStepForAddMember(selected), text);
    render();
  }
  return "";
}

function updateExchange(value: string): void {
  if (model.busy || model.screen.kind !== "add-member") return;
  if (["invite", "await-reply", "paste-invite"].includes(model.screen.step) ||
      (model.screen.step === "reply" && model.crossedReply)) {
    const receipt = !model.pairingPeer && value.trim().startsWith("p2pack1:");
    if (receipt) {
      const issue = routeExchange(value.trim());
      if (!issue) return;
      model = { ...model, connectionInput: value, error: null, notice: issue };
      render();
      return;
    }
    model = { ...model, connectionInput: value, error: null, notice: null };
    // The exchange box's action may flip (generate-reply ↔ submit-reply) as the
    // text becomes valid. render() rebuilds that but keeps the caret when the
    // controls are unchanged, so typing stays uninterrupted (ticket 44).
    render();
  } else if (["reserve", "method"].includes(model.screen.step)) {
    model = { ...model, connectionInput: value };
    const trimmed = value.trim();
    // Complete, recognized text advances to another step; that exchange box is
    // about to be replaced, so dispatching it with a rebuild is correct.
    if (trimmed && exchangeHintFor(trimmed) === null) {
      routeExchange(trimmed);
      return;
    }
    const hint = exchangeHintFor(trimmed);
    if (hint) {
      model = setNotice(model, hint);
    }
    render();
  }
}

/** The hint below the exchange box for the current draft (ticket 44). */
function exchangeHintText(): string {
  return exchangeHintFor(model.connectionInput.trim()) ?? "";
}

root.addEventListener("input", (event) => {
  pasteGeneration++;
  const target = event.target;
  if (!(target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement)) {
    return;
  }
  switch (target.dataset.field) {
    case "exchange":
      updateExchange(target.value);
      break;
    case "data-dir":
      model = setDataDirInput(model, target.value);
      break;
    case "network-name":
      model = updateNetworkName(model, target.value);
      break;
    case "local-display-name":
      model = updateLocalDisplayName(model, target.value);
      break;
    case "personal-note":
      model = { ...model, personalNote: target.value };
      break;
    case "identity-network-name":
      // Update the validation message and save button in place: a full rebuild
      // would replace the focused input on every keystroke (ticket 14/44).
      model = updateIdentityNetworkName(model, target.value);
      applyInplace(syncIdentityEditor);
      return;
    case "identity-device-name":
      model = updateIdentityDeviceName(model, target.value);
      applyInplace(syncIdentityEditor);
      return;
    case "member-note": {
      const peer = target.dataset.peer;
      if (peer && model.snapshot?.config?.peers.some(item => item.ip === peer)) {
        model = { ...model, memberNotes: { ...model.memberNotes, [peer]: target.value } };
      }
      break;
    }
    case "credential":
      model = updateCredential(model, target.value);
      void previewCredential(target.value);
      break;
    case "creator-ip":
      model = { ...model, creatorIp: target.value };
      break;
    case "requested-ip":
      model = { ...model, requestedIp: target.value };
      break;
    case "receipt-input":
      model = setReceiptInput(model, target.value);
      break;
    case "manual-peer":
      model = setManualPeer(model, target.value);
      break;
    default:
      return;
  }
  syncActions();
  void syncWizardDirty();
});

root.addEventListener("click", (event) => {
  const element = (event.target as HTMLElement).closest<HTMLElement>("[data-action]");
  if (!element) {
    return;
  }
  const id = element.dataset.action;
  if (!id) {
    return;
  }
  // The click landed on the deferred node: let the action's own render win
  // instead of a stale deferred flush (ticket 44).
  renderDeferred = false;
  void handleAction(id, element).catch((error) => {
    model = setBusy(setError(model, toUiError(error)), false);
    render();
  });
});

document.addEventListener("focusin", (event) => {
  const focus = fieldFocusOf(event.target instanceof Element ? event.target : null);
  if (focus) {
    lastFieldFocus = focus;
    lastFieldFocusScreen = currentScreenKey();
  }
});

// Once the user leaves the field they were typing in, apply any markup that was
// skipped to protect their caret (ticket 44).
document.addEventListener("focusout", (event) => {
  if (!isTextFieldLike(event.target instanceof Element ? event.target : null)) {
    return;
  }
  // Defer a task: a focusin on the next field (or a click) may still land.
  window.setTimeout(() => {
    if (!composing && !pointerGestureActive && !isTextFieldLike(document.activeElement)) {
      flushTypingRender();
    }
  }, 0);
});

// When the window is minimized and restored, WebView2 can drop focus while
// keeping the DOM focus; re-assert the last focused field so it stays
// clickable and does not lose focus after a short delay (ticket 39).
//
// Only a genuinely lost focus (body/null active element) is restored. When the
// user deliberately focused a button or other control before the window was
// deactivated, that control keeps focus instead of being pulled back to an old
// text input by the restore event.
//
// The remembered field is also scoped to the screen it was captured on: after a
// screen change the previous screen's field must never be focused again
// (ticket 44).
function restoreFocusIfLost(): void {
  if (lastFieldFocusScreen !== null && lastFieldFocusScreen !== currentScreenKey()) {
    return;
  }
  if (
    shouldRestoreFieldFocus({
      active: document.activeElement,
      body: document.body,
      documentElement: document.documentElement,
      pointerDown: pointerGestureActive || composing,
    })
  ) {
    restoreFieldFocus(root, lastFieldFocus);
  }
}
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState !== "visible") {
    return;
  }
  restoreFocusIfLost();
});
window.addEventListener("focus", restoreFocusIfLost);

async function bootstrap(): Promise<void> {
  try {
    await api.onCloseConfirmRequested((payload) => {
      model = setCloseConfirmOpen(
        model,
        true,
        payload.kind,
        payload.title,
        payload.message,
      );
      render();
    });
    await api.onCloseIgnored(() => {
      model = setError(model, {
        code: "uac.pending",
        category: "uac",
        message_zh: "请先在系统弹窗中选择“允许”或“取消”",
        detail: null,
      });
      render();
    });
    await api.onEngineChanged((view: EngineView) => {
      refreshGeneration++;
      model = applyEngineView(model, view);
      render();
    });
    await api.onEngineEvent((payload: EngineEventPayload) => {
      const previous = model;
      model = applyEngineEvent(model, payload);
      if (previous !== model && model.snapshot?.engine.event_seq === payload.seq) observeQuality(payload.event);
      if (model.screen.kind === "add-member" && model.screen.step === "join-credential" &&
          payload.event && typeof payload.event === "object" && "JoinCredential" in payload.event) {
        successNotice("邀请已保存，请将入网凭证发给对方");
      } else render();
      if (eventChangesStatus(payload.event)) {
        scheduleEngineRefresh();
      }
    });
    await api.onEngineGap(() => {
      invalidateEngineStatus();
      model = markOneTimeLost(
        model,
        "事件流出现缺口，一次性文本无法恢复。",
      );
      render();
      scheduleEngineRefresh();
    });
    await api.onEngineInstanceChanged(() => {
      invalidateEngineStatus();
      model = markOneTimeLost(
        model,
        "引擎实例已变化，一次性文本无法恢复。",
      );
      render();
      scheduleEngineRefresh();
    });
    await refresh();
    const phase = model.snapshot?.engine.phase;
    if (phase === "running") {
      // The GUI process may have outlived a WebView rebuild. Reconcile with a
      // fresh snapshot + event_seq; all actions stay disabled until it completes
      // (SPEC §18.7.8). One-time texts are never restored.
      model = beginRecovery(model);
      render();
      try {
        const view = await api.recoverSession();
        model = applyEngineView(model, view);
      } catch (error) {
        try {
          await refresh();
        } catch {
          model = setError(model, toUiError(error));
        }
      }
      model = recoverAfterReload(
        model,
        "WebView 重建后一次性文本无法恢复；已按快照恢复引擎、成员与预留。",
      );
      if (model.screen.kind === "recovering") {
        model = finishRecovery(model);
      }
    } else if (phase === "starting" || phase === "stopping") {
      model = setNotice(
        model,
        "正在与引擎对账；一次性文本无法从快照恢复。请等待当前操作完成。",
      );
    }
    render();
  } catch (error) {
    model = setBusy(setError(model, toUiError(error)), false);
    render();
  }
}

void bootstrap();

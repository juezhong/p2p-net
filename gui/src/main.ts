import "./styles.css";

import { api } from "./api";
import {
  cancelWizard,
  chooseRole,
  hydrate,
  initialModel,
  openDelete,
  openEdit,
  primaryAction,
  receiptStep,
  secondaryActions,
  setBusy,
  setCloseConfirmOpen,
  setDataDirError,
  setDataDirInput,
  setDeleteConfirmed,
  setDiagnostics,
  setError,
  startWizard,
  toggleDiagnostics,
  updateCredential,
  updateLocalDisplayName,
  updateNetworkName,
  wizardDirty,
  type Action,
  type Model,
  type UiError,
} from "./model";

const rootElement = document.querySelector<HTMLDivElement>("#app");
if (!rootElement) {
  throw new Error("missing #app root");
}
const root: HTMLDivElement = rootElement;

let model: Model = initialModel();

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

function render(): void {
  root.innerHTML = `
    <header class="topbar">
      <div class="brand">p2p-net <span class="version">v${esc(
        model.snapshot?.version ?? "",
      )}</span></div>
      <button class="btn ghost" data-action="toggle-diagnostics">诊断</button>
    </header>
    ${model.error ? errorBanner(model.error) : ""}
    <main class="content">${screenHtml()}</main>
    ${diagnosticsOverlay()}
    ${closeModal()}
  `;
  syncActions();
  void syncWizardDirty();
}

function errorBanner(error: UiError): string {
  return `<div class="banner error" role="alert">${esc(error.message_zh)}${
    error.detail ? `<span class="detail">${esc(error.detail)}</span>` : ""
  }</div>`;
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
      return `<section class="card">
        <h1>尚未配置</h1>
        <p class="muted">先创建一个网络，或使用邀请方给出的入网凭证加入。</p>
        <div class="actions">${actionButton(primaryAction(model), "primary")}
          ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
        <div class="action disabled-hint">
          <button class="btn" disabled>启动网络</button>
          <span class="reason">尚未配置</span>
        </div>
      </section>`;
    case "configured":
      return configuredHtml();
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

function configuredHtml(): string {
  const config = model.snapshot?.config;
  if (!config) {
    return `<section class="card"><p class="muted">配置摘要不可用。</p></section>`;
  }
  const role = config.role === "creator" ? "创建者（.1）" : "加入者";
  const displayName = model.snapshot?.local_display_name;
  return `<section class="card">
    <div class="status-row">
      <h1>已配置 · 未启动</h1>
      <span class="badge">引擎已停止</span>
    </div>
    <dl class="summary">
      <dt>网络名</dt><dd>${esc(config.network_name)}</dd>
      <dt>本机地址</dt><dd>${esc(config.virtual_ip)}（${role}）</dd>
      <dt>成员</dt><dd>${config.peer_count} 个</dd>
      <dt>MTU / TUN</dt><dd>${config.mtu} / ${esc(config.tun_name)}</dd>
      <dt>本机显示名</dt><dd>${displayName ? esc(displayName) : "未设置"}</dd>
    </dl>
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
      <h1>配置向导 · 选择角色</h1>
      <p class="muted">创建网络与加入网络互斥，必须显式选择，没有默认项。</p>
      <div class="role-grid">
        <button class="role ${model.role === "create" ? "selected" : ""}" data-action="role-create">
          <strong>创建网络</strong><span>成为 10.77.0.1，随后生成入网凭证邀请成员</span>
        </button>
        <button class="role ${model.role === "join" ? "selected" : ""}" data-action="role-join">
          <strong>加入网络</strong><span>粘贴邀请方给出的 p2pjoin1: 凭证</span>
        </button>
      </div>
      <div class="actions">${actionButton(primaryAction(model), "primary")}
        ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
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
      <dl class="summary compact">
        <dt>本机地址</dt><dd>10.77.0.1（只读）</dd>
      </dl>
      <details class="advanced"><summary>高级</summary>
        <dl class="summary compact">
          <dt>MTU</dt><dd>1160</dd><dt>TUN</dt><dd>p2pnet0</dd>
        </dl>
      </details>
      <div class="actions">${actionButton(primaryAction(model), "primary")}
        ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
      <p class="hint">完成配置只写入 config.toml；本票不启动引擎、不建立连接、不信任任何人。</p>
    </section>`;
  }
  if (step === "join") {
    return `<section class="card">
      <h1>加入网络</h1>
      <label class="field"><span>入网凭证</span>
        <textarea data-field="credential" rows="3" spellcheck="false"
          placeholder="p2pjoin1:…">${esc(model.credential)}</textarea>
      </label>
      <label class="field"><span>本机显示名（可选）</span>
        <input data-field="local-display-name" value="${esc(model.localDisplayName)}" autocomplete="off" />
      </label>
      <div class="actions">${actionButton(primaryAction(model), "primary")}
        ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
      <p class="hint">本机地址由凭证决定；完成后会显示一次性 p2pack1: 回执，需发回邀请方。</p>
    </section>`;
  }
  return `<section class="card">
    <h1>把回执发回邀请方</h1>
    <p class="muted">这是入网回执，只显示这一次。离开此页后无法恢复。</p>
    <pre class="receipt" data-testid="join-receipt">${esc(model.receipt ?? "")}</pre>
    <div class="actions">${actionButton(primaryAction(model), "primary")}</div>
  </section>`;
}

function editHtml(): string {
  const peers = model.snapshot?.config?.peers ?? [];
  const peerRows =
    peers.length === 0
      ? `<p class="muted">当前没有已配置成员。</p>`
      : peers
          .map(
            (peer) => `<label class="field peer">
              <span>${esc(peer.ip)}</span>
              <input data-peer="${esc(peer.ip)}" data-original="${esc(peer.label ?? "")}"
                value="${esc(peer.label ?? "")}" autocomplete="off" />
            </label>`,
          )
          .join("");
  return `<section class="card">
    <h1>修改配置</h1>
    <p class="muted">v1 只允许修改显示名（不是身份）；其他字段只读。运行中不提供此入口。</p>
    <label class="field"><span>本机显示名</span>
      <input data-field="local-display-name" value="${esc(model.localDisplayName)}" autocomplete="off" />
    </label>
    <h2>成员显示名</h2>
    ${peerRows}
    <div class="actions">${actionButton(primaryAction(model), "primary")}
      ${actionButton(secondaryActions(model)[0]!, "secondary")}</div>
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
  const rows = data
    ? [
        ["版本", data.version],
        ["阶段", data.phase],
        ["数据目录", data.data_dir ?? "未确认"],
        ["配置文件", data.config_path ?? "—"],
        ["预留文件", `${data.reservations_path ?? "—"}${data.reservations_present ? "" : "（不存在）"}`],
        ["日志目录", data.log_dir],
        ["本机显示名", data.local_display_name ?? "未设置"],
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
  return `<div class="overlay" role="dialog" aria-label="诊断">
    <div class="overlay-card">
      <header class="status-row"><h2>诊断（只读）</h2>
        <button class="btn ghost" data-action="toggle-diagnostics">关闭</button></header>
      <dl class="summary compact">${rows}</dl>
      <p class="hint">本票不导出诊断包；不显示凭证、回执或 nonce。</p>
    </div>
  </div>`;
}

function closeModal(): string {
  if (!model.closeConfirmOpen) {
    return "";
  }
  return `<div class="modal-backdrop" role="dialog" aria-modal="true">
    <div class="modal">
      <h2>丢弃未提交的输入并退出？</h2>
      <p class="muted">配置向导中的输入尚未提交，退出后无法恢复。</p>
      <div class="actions">
        <button class="btn danger" data-action="close-confirm-yes">丢弃并退出</button>
        <button class="btn secondary" data-action="close-confirm-no">取消</button>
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

async function refresh(): Promise<void> {
  model = hydrate(await api.state());
}

function peerEdits(): Array<{ ip: string; label: string; original: string }> {
  return Array.from(root.querySelectorAll<HTMLInputElement>("input[data-peer]")).map(
    (input) => ({
      ip: input.dataset.peer ?? "",
      label: input.value,
      original: input.dataset.original ?? "",
    }),
  );
}

async function handleAction(id: string, element: HTMLElement): Promise<void> {
  switch (id) {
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
      await withBusy(async () => {
        const snapshot = await api.createNetwork(
          model.networkName,
          model.localDisplayName,
        );
        model = hydrate(snapshot);
      });
      break;
    case "complete-join":
      await withBusy(async () => {
        const outcome = await api.joinNetwork(
          model.credential,
          model.localDisplayName,
        );
        model = { ...receiptStep(model, outcome.receipt), snapshot: outcome.snapshot };
      });
      break;
    case "finish-receipt":
      await withBusy(async () => {
        await refresh();
      });
      break;
    case "open-edit":
      model = openEdit(model);
      render();
      break;
    case "open-delete":
      model = openDelete(model);
      render();
      break;
    case "cancel-edit":
    case "cancel-delete":
      await withBusy(async () => {
        await refresh();
      });
      break;
    case "save-edit": {
      const edits = peerEdits();
      await withBusy(async () => {
        for (const edit of edits) {
          if (edit.label !== edit.original) {
            await api.renamePeer(edit.ip, edit.label);
          }
        }
        const snapshot = await api.setLocalDisplayName(model.localDisplayName);
        model = hydrate(snapshot);
      });
      break;
    }
    case "toggle-delete-confirm":
      model = setDeleteConfirmed(
        model,
        (element as HTMLInputElement).checked,
      );
      syncActions();
      break;
    case "confirm-delete":
      await withBusy(async () => {
        const snapshot = await api.deleteConfig();
        model = hydrate(snapshot);
      });
      break;
    case "toggle-diagnostics": {
      if (!model.diagnosticsOpen) {
        try {
          model = setDiagnostics(model, await api.diagnostics());
        } catch (error) {
          model = setError(model, toUiError(error));
        }
      }
      model = toggleDiagnostics(model);
      render();
      break;
    }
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

root.addEventListener("input", (event) => {
  const target = event.target;
  if (!(target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement)) {
    return;
  }
  switch (target.dataset.field) {
    case "data-dir":
      model = setDataDirInput(model, target.value);
      break;
    case "network-name":
      model = updateNetworkName(model, target.value);
      break;
    case "local-display-name":
      model = updateLocalDisplayName(model, target.value);
      break;
    case "credential":
      model = updateCredential(model, target.value);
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
  void handleAction(id, element).catch((error) => {
    model = setBusy(setError(model, toUiError(error)), false);
    render();
  });
});

async function bootstrap(): Promise<void> {
  try {
    await api.onCloseConfirmRequested(() => {
      model = setCloseConfirmOpen(model, true);
      render();
    });
    await refresh();
    render();
  } catch (error) {
    model = setBusy(setError(model, toUiError(error)), false);
    render();
  }
}

void bootstrap();

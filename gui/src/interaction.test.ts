import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type EngineView, type PeerRow } from "./model";

const api = vi.hoisted(() => ({
  state: vi.fn(),
  setWizardDirty: vi.fn(),
  onCloseConfirmRequested: vi.fn(),
  onCloseIgnored: vi.fn(),
  onEngineChanged: vi.fn(),
  onEngineEvent: vi.fn(),
  onEngineGap: vi.fn(),
  onEngineInstanceChanged: vi.fn(),
}));
vi.mock("./api", () => ({ api }));

const saved: AppSnapshot = {
  phase: "configured", data_dir: "D:\\net", default_data_dir: "D:\\net",
  data_dir_error: null, config_error: null, reservations_error: null,
  local_display_name: "工作电脑", version: "0.2.0", log_dir: "logs",
  config: {
    network_name: "home", virtual_ip: "10.77.0.1", role: "creator",
    peer_count: 1, mtu: 1160, tun_name: "p2pnet0",
    peers: [{ ip: "10.77.0.5", label: null }],
  },
  offline_reservations: [], engine: stoppedEngine(),
};

let html = "";
let writes: string[] = [];
const rootListeners = new Map<string, ((event: unknown) => void)[]>();
const windowListeners = new Map<string, ((event: unknown) => void)[]>();
let timers: (() => void)[] = [];

const root = {
  get innerHTML() { return html; },
  set innerHTML(value: string) { html = value; writes.push(value); },
  querySelector: () => null,
  contains: (_element: unknown) => false,
  addEventListener(name: string, handler: (event: unknown) => void) {
    const list = rootListeners.get(name) ?? [];
    list.push(handler);
    rootListeners.set(name, list);
  },
};

function member(ip: string): PeerRow {
  return {
    ip, state: "idle", label: null, rtt_ms: null, sent_packets: 0, received_packets: 0,
    sent_bytes: 0, received_bytes: 0, drop_total: 0, effective_mtu: 1160,
    last_failure: null, remote_left: null, unpersisted: false, actions: ["reprime"],
  };
}

function running(): EngineView {
  return {
    ...stoppedEngine(), phase: "running", instance_id: "a".repeat(32), event_seq: "1",
    status: {
      engine_state: "running", peer_total: 1, peers: [member("10.77.0.5")],
      peer_connected: 0, unpersisted_peers: 0, drop_unknown_address: 0,
      drop_peer_offline: 0, drop_invalid: 0, overview: "no_members", reservations: [],
    },
  };
}

beforeEach(async () => {
  vi.resetModules();
  vi.clearAllMocks();
  html = "";
  writes = [];
  rootListeners.clear();
  windowListeners.clear();
  timers = [];
  vi.stubGlobal("document", {
    querySelector: () => root,
    addEventListener: vi.fn(),
    activeElement: null,
    body: null,
    documentElement: null,
  });
  vi.stubGlobal("window", {
    setTimeout: vi.fn((callback: () => void) => { timers.push(callback); return timers.length; }),
    addEventListener: vi.fn((name: string, handler: (event: unknown) => void) => {
      const list = windowListeners.get(name) ?? [];
      list.push(handler);
      windowListeners.set(name, list);
    }),
  });
  api.state.mockResolvedValue(saved);
  await import("./main");
  await vi.waitFor(() => expect(api.setWizardDirty).toHaveBeenCalled());
});

afterEach(() => { vi.unstubAllGlobals(); });

it("defers a re-render while the pointer is held down and flushes it after release", () => {
  expect(html).toContain('data-action="open-edit"');
  writes = [];
  for (const handler of rootListeners.get("pointerdown") ?? []) {
    handler({ button: 0, pointerType: "mouse", target: { closest: () => ({ dataset: { action: "open-edit" } }) } });
  }
  api.onEngineChanged.mock.calls[0][0](running());
  expect(writes).toEqual([]);
  expect(html).not.toContain('data-action="stop-network"');
  for (const handler of windowListeners.get("pointerup") ?? []) handler({});
  // A macrotask is queued so the click event can run before the deferred DOM update.
  expect(writes).toEqual([]);
  expect(timers.length).toBeGreaterThan(0);
  timers[timers.length - 1]!();
  expect(html).toContain('data-action="stop-network"');
});

it("does not replace the button node when a re-render produces identical markup", () => {
  expect(html).toContain('data-action="open-edit"');
  writes = [];
  api.onEngineEvent.mock.calls[0][0]({ seq: "2", event: { PeerState: { peer: "10.77.0.5", state: "idle" } } });
  expect(writes).toEqual([]);
});

it("does not steal focus to a previous field while the pointer is on a control", async () => {
  const docListeners = new Map<string, ((event: unknown) => void)[]>();
  const body = { getAttribute: () => null };
  class Field {
    dataset = { field: "network-name" };
    selectionStart = 0;
    selectionEnd = 0;
    focused = false;
    getAttribute(name: string) { return name === "data-field" ? "network-name" : null; }
    focus() { this.focused = true; (document as unknown as { activeElement: unknown }).activeElement = this; }
    setSelectionRange() {}
  }
  const field = new Field();
  vi.stubGlobal("Element", Field);
  vi.stubGlobal("HTMLInputElement", Field);
  vi.stubGlobal("document", {
    querySelector: () => root,
    addEventListener: vi.fn((name: string, handler: (event: unknown) => void) => {
      const list = docListeners.get(name) ?? [];
      list.push(handler);
      docListeners.set(name, list);
    }),
    activeElement: body,
    body,
    documentElement: body,
  });
  const originalQuerySelector = root.querySelector;
  root.querySelector = (() => field) as unknown as typeof root.querySelector;
  root.contains = (element: unknown) => element === field;
  vi.resetModules();
  html = "";
  writes = [];
  rootListeners.clear();
  windowListeners.clear();
  timers = [];
  api.state.mockResolvedValue(saved);
  await import("./main");
  await vi.waitFor(() => expect(api.setWizardDirty).toHaveBeenCalled());
  // A previous field is remembered from an earlier focusin.
  field.focus();
  for (const handler of docListeners.get("focusin") ?? []) handler({ target: field });
  // Focus is genuinely lost (body), and the user presses a button after switching back.
  (document as unknown as { activeElement: unknown }).activeElement = body;
  field.focused = false;
  for (const handler of rootListeners.get("pointerdown") ?? []) {
    handler({ button: 0, pointerType: "mouse", target: { closest: () => ({ dataset: { action: "open-edit" } }) } });
  }
  for (const handler of windowListeners.get("focus") ?? []) handler({});
  expect(field.focused).toBe(false);
  // After the gesture ends, a genuinely lost focus is restored again.
  for (const handler of windowListeners.get("pointerup") ?? []) handler({});
  timers[timers.length - 1]?.();
  for (const handler of windowListeners.get("focus") ?? []) handler({});
  expect(field.focused).toBe(true);
  root.querySelector = originalQuerySelector;
  root.contains = () => false;
});

it("cancels the deferred flush when the click lands before its timer runs", async () => {
  expect(html).toContain('data-action="open-edit"');
  // A fresh root to drop the focus test's patched querySelector/contains stubs.
  const freshRoot = {
    get innerHTML() { return html; },
    set innerHTML(value: string) { html = value; writes.push(value); },
    querySelector: () => null,
    contains: () => false,
    addEventListener(name: string, handler: (event: unknown) => void) {
      const list = rootListeners.get(name) ?? [];
      list.push(handler);
      rootListeners.set(name, list);
    },
  };
  vi.stubGlobal("document", { querySelector: () => freshRoot, addEventListener: vi.fn(), activeElement: null, body: null, documentElement: null });
  vi.resetModules();
  html = "";
  writes = [];
  rootListeners.clear();
  windowListeners.clear();
  timers = [];
  api.state.mockResolvedValue(saved);
  await import("./main");
  await vi.waitFor(() => expect(api.setWizardDirty).toHaveBeenCalled());
  // Wait for the initial render before clearing writes; a deferred flush may
  // still be pending from the previous module instance.
  await vi.waitFor(() => expect(html).toContain('data-action="open-edit"'));
  writes = [];
  for (const handler of rootListeners.get("pointerdown") ?? []) {
    handler({ button: 0, pointerType: "mouse" });
  }
  // Same event instance must be used: mock.calls[0] came from the first module load.
  const calls = api.onEngineChanged.mock.calls;
  const onEngineChanged = calls[calls.length - 1]![0];
  onEngineChanged(running());
  expect(writes).toEqual([]);
  // Real order: pointerup schedules the flush, then click runs the action's own
  // render; the flush must not overwrite the edit screen the click opened.
  for (const handler of windowListeners.get("pointerup") ?? []) handler({});
  for (const handler of rootListeners.get("click") ?? []) {
    handler({ target: { closest: () => ({ dataset: { action: "open-edit" } }) } });
  }
  await Promise.resolve();
  expect(html).toContain('data-action="cancel-edit"');
  const before = writes.length;
  for (const timer of timers) timer();
  expect(writes.length).toBe(before);
});

it("skips the DOM rebuild while a text field is focused and the controls are unchanged", async () => {
  // Open settings with a text field focused; engine events that keep the same
  // controls must not rewrite the root (which would replace the node).
  const field = {
    dataset: { field: "network-name" },
    selectionStart: 2, selectionEnd: 2,
    getAttribute(name: string) { return name === "data-field" ? "network-name" : null; },
    focus() { (document as unknown as { activeElement: unknown }).activeElement = field; },
    setSelectionRange() {},
  };
  class Field {
    dataset = { field: "network-name" };
    selectionStart = 2; selectionEnd = 2;
    getAttribute(name: string) { return name === "data-field" ? "network-name" : null; }
    focus() {}
    setSelectionRange() {}
  }
  vi.stubGlobal("Element", Field);
  vi.stubGlobal("HTMLInputElement", Field);
  vi.stubGlobal("HTMLTextAreaElement", class extends Field {});
  vi.stubGlobal("document", {
    querySelector: () => root,
    addEventListener: vi.fn(),
    activeElement: field,
    body: { getAttribute: () => null },
    documentElement: { getAttribute: () => null },
  });
  const originalQS = root.querySelector;
  root.querySelector = ((selector: string) => {
    if (selector === '[data-field="network-name"]') return field;
    if (selector === '[data-action="save-edit"]') return null;
    return originalQS();
  }) as unknown as typeof root.querySelector;
  root.contains = (element: unknown) => element === field || (element as { isTyped?: boolean })?.isTyped === true;
  vi.resetModules();
  html = "";
  writes = [];
  rootListeners.clear();
  windowListeners.clear();
  timers = [];
  api.state.mockResolvedValue(saved);
  await import("./main");
  await vi.waitFor(() => expect(api.setWizardDirty).toHaveBeenCalled());
  // From the dashboard, open settings so the model is on the edit screen.
  for (const handler of rootListeners.get("click") ?? []) {
    handler({ target: { closest: () => ({ dataset: { action: "open-edit" } }) } });
  }
  await vi.waitFor(() => expect(html).toContain('data-action="save-edit"'));
  // Simulate the user typing: the focused field is the network name and its
  // model value is already in sync.
  const inputHandler = rootListeners.get("input")?.[0];
  class Input {
    isTyped = true;
    dataset = { field: "network-name" };
    value = "home2";
    selectionStart = 5; selectionEnd = 5;
    getAttribute(name: string) { return name === "data-field" ? "network-name" : null; }
  }
  vi.stubGlobal("HTMLInputElement", Input);
  const typed = new Input();
  (document as unknown as { activeElement: unknown }).activeElement = typed;
  writes = [];
  inputHandler?.({ target: typed });
  expect(writes).toEqual([]);
  // An engine status change that keeps the same controls (still stopped, so
  // the settings fields remain editable) also skips the rebuild.
  api.onEngineChanged.mock.calls[0][0]({ ...stoppedEngine(), event_seq: "9" });
  expect(writes).toEqual([]);
  root.querySelector = originalQS;
  root.contains = () => false;
});

it("defers a rebuild during IME composition and flushes after compositionend", () => {
  // The root's composition listeners are registered at module load.
  writes = [];
  for (const handler of rootListeners.get("compositionstart") ?? []) handler({});
  api.onEngineChanged.mock.calls[0][0](running());
  expect(writes).toEqual([]);
  for (const handler of rootListeners.get("compositionend") ?? []) handler({});
  expect(timers.length).toBeGreaterThan(0);
  timers[timers.length - 1]!();
  expect(writes.length).toBeGreaterThan(0);
});

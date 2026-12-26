// Focus preservation for the full-innerHTML render in main.ts.
//
// `render()` rebuilds every input/textarea, so any async re-render (engine
// event, status refresh, WebView restore) would otherwise drop focus and
// selection. This module captures the focused field before a rebuild and
// restores it afterwards, keyed by the stable `data-field` (plus `data-peer`
// for per-member notes). Ticket 39.

/** Identity of a focused form field inside the app. */
export interface FieldFocus {
  field: string;
  peer: string | null;
  selectionStart: number | null;
  selectionEnd: number | null;
}

function isTextField(element: Element | null): element is HTMLInputElement | HTMLTextAreaElement {
  return element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement;
}

/** Build a focus descriptor for a text field, or null for anything else. */
export function fieldFocusOf(element: Element | null): FieldFocus | null {
  if (!isTextField(element)) {
    return null;
  }
  const field = element.getAttribute("data-field");
  if (!field) {
    return null;
  }
  return {
    field,
    peer: element.getAttribute("data-peer"),
    selectionStart: element.selectionStart ?? null,
    selectionEnd: element.selectionEnd ?? null,
  };
}

/** Capture the app's focused field if the active element lives inside `root`. */
export function captureActiveField(root: HTMLElement): FieldFocus | null {
  const active = document.activeElement;
  if (!active || !root.contains(active)) {
    return null;
  }
  return fieldFocusOf(active);
}

/** CSS attribute selector for a focus descriptor (values escaped). */
function focusSelector(focus: FieldFocus): string {
  const quote = (value: string) => value.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
  const field = `[data-field="${quote(focus.field)}"]`;
  return focus.peer === null ? field : `${field}[data-peer="${quote(focus.peer)}"]`;
}

/** HTML-escaped attribute value, matching `esc()` in main.ts. */
function htmlAttr(value: string): string {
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

/**
 * Whether freshly rendered HTML still contains the field described by `focus`.
 *
 * `render()` may skip a DOM rebuild while the user is typing, but only when the
 * focused field survives in the new markup. A screen change that drops the
 * field must rebuild immediately so the user sees the new screen (ticket 44).
 */
export function htmlHasField(html: string, focus: FieldFocus): boolean {
  const field = `data-field="${htmlAttr(focus.field)}"`;
  if (!html.includes(field)) {
    return false;
  }
  return focus.peer === null || html.includes(`data-peer="${htmlAttr(focus.peer)}"`);
}

/**
 * The controls a screen offers, as a comparable signature (ticket 44).
 *
 * Skipping a rebuild while the user types is only safe when the set of inputs
 * and actions is unchanged: if a button changes identity (e.g. `generate-reply`
 * becomes `submit-reply`) or a field appears, the DOM must be rebuilt. Text
 * inside existing nodes is updated in place and does not affect the signature.
 */
export function controlSignature(html: string): string {
  const tokens = html.match(/data-(?:field|action|peer)="[^"]*"/g) ?? [];
  return tokens.sort().join("|");
}

/**
 * Focus the field described by `focus` and restore its selection.
 *
 * Refuses fields that can no longer accept input (`disabled`/`readonly`), so a
 * rebuild never strands focus in a field that silently ignores keystrokes.
 */
export function restoreFieldFocus(root: HTMLElement, focus: FieldFocus | null): boolean {
  if (!focus) {
    return false;
  }
  const element = root.querySelector(focusSelector(focus));
  if (!isTextField(element) || element.disabled || element.readOnly) {
    return false;
  }
  element.focus({ preventScroll: true });
  if (focus.selectionStart !== null) {
    const end = focus.selectionEnd ?? focus.selectionStart;
    try {
      element.setSelectionRange(focus.selectionStart, end);
    } catch {
      // Unsupported for the field's type; the caret position is best-effort.
    }
  }
  return true;
}

/**
 * Whether a form field may hold focus for typing right now (ticket 44):
 * rendered, not disabled, the user is not holding the primary pointer button,
 * no other text field is already focused, and no IME composition is running.
 * Used before focusing a field programmatically (e.g. the new-reservation
 * address) so the app never steals the caret.
 */
export function canAutoFocus(options: {
  exists: boolean;
  disabled: boolean;
  pointerDown: boolean;
  textInputFocused: boolean;
  composing?: boolean;
}): boolean {
  return options.exists && !options.disabled && !options.pointerDown &&
    !options.textInputFocused && !options.composing;
}

/**
 * Whether a screen change must drop the remembered focus (ticket 44): a field
 * from the previous screen must never be restored onto a different screen.
 * The screen is keyed by kind and step (wizard/add-member), not by other state,
 * so ordinary re-renders and async updates keep the remembered field.
 */
export function screenIdentity(screen: { kind: string; step?: string }): string {
  return screen.kind === "wizard" || screen.kind === "add-member"
    ? `${screen.kind}:${screen.step ?? ""}`
    : screen.kind;
}

/**
 * Whether the active element is a "no focus" placeholder.
 *
 * WebView2 can drop focus while the window is minimized and restore it to the
 * document body (or leave no active element at all). Only that state means the
 * user's focus was actually lost; an intentionally focused button, link or
 * other control must never be stolen back to a previous text field (ticket 39).
 */
export function focusWasLost(active: Element | null, body: Element | null, documentElement: Element | null): boolean {
  return active === null || active === body || active === documentElement;
}

/**
 * Whether `window.focus` / `visibilitychange` should put focus back into the
 * last text field (ticket 44).
 *
 * Even a genuinely lost focus must not be restored while the user holds the
 * primary pointer button down: the browser only moves focus to a button on
 * mousedown, so restoring first would steal the click (ticket 44).
 */
export function shouldRestoreFieldFocus(options: {
  active: Element | null;
  body: Element | null;
  documentElement: Element | null;
  pointerDown: boolean;
}): boolean {
  if (options.pointerDown) {
    return false;
  }
  return focusWasLost(options.active, options.body, options.documentElement);
}

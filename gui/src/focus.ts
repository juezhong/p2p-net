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

/** Focus the field described by `focus` and restore its selection. */
export function restoreFieldFocus(root: HTMLElement, focus: FieldFocus | null): boolean {
  if (!focus) {
    return false;
  }
  const selector = focus.peer
    ? `[data-field="${focus.field}"][data-peer="${focus.peer}"]`
    : `[data-field="${focus.field}"]`;
  const element = root.querySelector(selector);
  if (!isTextField(element)) {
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

import { describe, expect, it, vi } from "vitest";

import {
  canAutoFocus,
  controlSignature,
  focusWasLost,
  htmlHasField,
  restoreFieldFocus,
  screenIdentity,
  shouldRestoreFieldFocus,
  type FieldFocus,
} from "./focus";

describe("focus restore guard (ticket 39)", () => {
  it("restores only when the document body or no element owns focus", () => {
    const body = { tag: "body" } as unknown as Element;
    const root = { tag: "div" } as unknown as Element;
    expect(focusWasLost(null, body, root)).toBe(true);
    expect(focusWasLost(body, body, root)).toBe(true);
    expect(focusWasLost(root, body, root)).toBe(true);
  });

  it("never steals focus from a deliberately focused control", () => {
    const body = { tag: "body" } as unknown as Element;
    const documentElement = { tag: "html" } as unknown as Element;
    const button = { tag: "button" } as unknown as Element;
    const input = { tag: "input" } as unknown as Element;
    expect(focusWasLost(button, body, documentElement)).toBe(false);
    expect(focusWasLost(input, body, documentElement)).toBe(false);
  });
});

describe("focus restore pointer guard (ticket 44)", () => {
  const body = { tag: "body" } as unknown as Element;
  const documentElement = { tag: "html" } as unknown as Element;
  const button = { tag: "button" } as unknown as Element;

  it("does not restore while a primary pointer gesture is held down and focus is lost", () => {
    expect(shouldRestoreFieldFocus({
      active: body, body, documentElement, pointerDown: true,
    })).toBe(false);
  });

  it("still restores genuinely lost focus outside a pointer gesture", () => {
    expect(shouldRestoreFieldFocus({
      active: body, body, documentElement, pointerDown: false,
    })).toBe(true);
  });

  it("never restores over a deliberately focused control", () => {
    expect(shouldRestoreFieldFocus({
      active: button, body, documentElement, pointerDown: false,
    })).toBe(false);
  });
});

describe("focus scoping and typing-safety helpers (ticket 44)", () => {
  const focus = (field: string, peer: string | null = null): FieldFocus => ({
    field, peer, selectionStart: 0, selectionEnd: 0,
  });

  it("keys the screen by kind and by step for the multi-step screens", () => {
    expect(screenIdentity({ kind: "configured" })).toBe("configured");
    expect(screenIdentity({ kind: "wizard", step: "create" })).toBe("wizard:create");
    expect(screenIdentity({ kind: "wizard", step: "join" })).not.toBe(screenIdentity({ kind: "wizard", step: "create" }));
    expect(screenIdentity({ kind: "add-member", step: "reserve" })).toBe("add-member:reserve");
    expect(screenIdentity({ kind: "add-member" })).toBe("add-member:");
  });

  it("only auto-focuses a rendered, enabled field with no gesture, typing or IME", () => {
    const base = { exists: true, disabled: false, pointerDown: false, textInputFocused: false };
    expect(canAutoFocus(base)).toBe(true);
    expect(canAutoFocus({ ...base, exists: false })).toBe(false);
    expect(canAutoFocus({ ...base, disabled: true })).toBe(false);
    expect(canAutoFocus({ ...base, pointerDown: true })).toBe(false);
    expect(canAutoFocus({ ...base, textInputFocused: true })).toBe(false);
    expect(canAutoFocus({ ...base, composing: true })).toBe(false);
  });

  it("detects whether freshly rendered HTML still contains the focused field", () => {
    const html = '<input data-field="member-note" data-peer="10.77.0.2" value="x">';
    expect(htmlHasField(html, focus("member-note", "10.77.0.2"))).toBe(true);
    expect(htmlHasField(html, focus("member-note", "10.77.0.3"))).toBe(false);
    expect(htmlHasField(html, focus("requested-ip"))).toBe(false);
  });

  it("escapes the field and peer values before matching the markup", () => {
    const html = `<input data-field="a&quot;b" data-peer="p&#39;q">`;
    expect(htmlHasField(html, focus('a"b', "p'q"))).toBe(true);
  });

  it("treats a screen whose controls change as a rebuild, but ignores text changes", () => {
    const before = '<textarea data-field="exchange"></textarea><button data-action="generate-reply"></button>';
    const textOnly = '<textarea data-field="exchange">p2pnet1:x</textarea><button data-action="generate-reply"></button>';
    const flipped = '<textarea data-field="exchange"></textarea><button data-action="submit-reply"></button>';
    const added = '<textarea data-field="exchange"></textarea><input data-field="requested-ip"><button data-action="generate-reply"></button>';
    expect(controlSignature(textOnly)).toBe(controlSignature(before));
    expect(controlSignature(flipped)).not.toBe(controlSignature(before));
    expect(controlSignature(added)).not.toBe(controlSignature(before));
  });
});

describe("restoreFieldFocus never targets another field (ticket 44)", () => {
  it("does not focus anything when the field is absent from the rebuilt screen", () => {
    const focused: string[] = [];
    class Field {
      disabled = false;
      readOnly = false;
      constructor(public name: string) {}
      getAttribute(attr: string) { return attr === "data-field" ? this.name : null; }
      focus() { focused.push(this.name); }
      setSelectionRange() {}
    }
    const other = new Field("requested-ip");
    class TextArea {}
    vi.stubGlobal("HTMLInputElement", Field);
    vi.stubGlobal("HTMLTextAreaElement", TextArea);
    const root = {
      querySelector: (selector: string) =>
        selector.includes('"network-name"') ? null : other,
    } as unknown as HTMLElement;
    expect(restoreFieldFocus(root, {
      field: "network-name", peer: null, selectionStart: 1, selectionEnd: 1,
    })).toBe(false);
    expect(focused).toEqual([]);
    vi.unstubAllGlobals();
  });

  it("does not focus a disabled or read-only field", () => {
    const focused: string[] = [];
    class Field {
      disabled = true;
      readOnly = false;
      getAttribute() { return "exchange"; }
      focus() { focused.push("exchange"); }
      setSelectionRange() {}
    }
    class TextArea {}
    vi.stubGlobal("HTMLInputElement", Field);
    vi.stubGlobal("HTMLTextAreaElement", TextArea);
    const root = { querySelector: () => new Field() } as unknown as HTMLElement;
    expect(restoreFieldFocus(root, {
      field: "exchange", peer: null, selectionStart: 0, selectionEnd: 0,
    })).toBe(false);
    expect(focused).toEqual([]);
    vi.unstubAllGlobals();
  });
});

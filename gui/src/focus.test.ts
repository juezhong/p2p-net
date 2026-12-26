import { describe, expect, it } from "vitest";

import { focusWasLost, shouldRestoreFieldFocus } from "./focus";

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

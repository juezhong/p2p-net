import { describe, expect, it } from "vitest";

import { focusWasLost } from "./focus";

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

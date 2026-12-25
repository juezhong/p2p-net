import { describe, expect, it } from "vitest";
import {
  networkIdentities,
  networkIdentityDeviceIssue,
  networkNameIssue,
  type AppSnapshot,
} from "./model";

function snapshot(partial: Partial<AppSnapshot> = {}): AppSnapshot {
  return {
    phase: "configured",
    data_dir: null,
    default_data_dir: "data",
    data_dir_error: null,
    config: null,
    config_error: null,
    local_display_name: null,
    version: "test",
    log_dir: "logs",
    offline_reservations: [],
    reservations_error: null,
    ...partial,
  } as AppSnapshot;
}

describe("network identity names", () => {
  it("accepts a trimmed non-empty device name without control characters", () => {
    expect(networkIdentityDeviceIssue(" 游戏电脑 ")).toBeNull();
  });

  it("rejects empty, control-character and over-long device names", () => {
    expect(networkIdentityDeviceIssue("")).toBe("设备名不能为空");
    expect(networkIdentityDeviceIssue("   ")).toBe("设备名不能为空");
    expect(networkIdentityDeviceIssue("bad\nname")).toBe("设备名不能包含控制字符");
    expect(networkIdentityDeviceIssue("a".repeat(65))).toBe("设备名最多 64 个字符");
  });

  it("keeps the network name rules in sync with the identity record", () => {
    expect(networkNameIssue(" 周末 ")).toBeNull();
    expect(networkNameIssue("")).toBe("网络名不能为空");
    expect(networkNameIssue("bad\nname")).toBe("网络名不能包含控制字符");
  });
});

describe("networkIdentities", () => {
  const identity = {
    id: "0123456789abcdef0123456789abcdef",
    name: "周末",
    creator_id: "fedcba9876543210fedcba9876543210",
    creator_device: "游戏电脑",
  };

  it("returns an empty list for a missing snapshot or missing field", () => {
    expect(networkIdentities(null)).toEqual([]);
    expect(networkIdentities(snapshot())).toEqual([]);
  });

  it("exposes the creator and editable names without mutating the snapshot", () => {
    const snap = snapshot({ networks: [identity] });
    expect(networkIdentities(snap)).toEqual([identity]);
    expect(snap.networks).toEqual([identity]);
  });
});

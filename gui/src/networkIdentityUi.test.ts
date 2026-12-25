import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type NetworkIdentitySummary } from "./model";

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules(); });

const identity: NetworkIdentitySummary = {
  id: "0123456789abcdef0123456789abcdef",
  name: "周末",
  creator_id: "fedcba9876543210fedcba9876543210",
  creator_device: "游戏电脑",
};

function snapshot(networks: NetworkIdentitySummary[] = [identity], networksError: AppSnapshot["networks_error"] = null): AppSnapshot {
  return {
    phase: "configured", engine: stoppedEngine(), version: "test", data_dir: "D:\\data",
    default_data_dir: "D:\\data", data_dir_error: null, config_error: null, log_dir: "logs",
    local_display_name: null, offline_reservations: [], reservations_error: null,
    networks, networks_error: networksError,
    config: {
      network_name: "我的网络", virtual_ip: "10.77.0.1", role: "creator",
      peer_count: 0, mtu: 1160, tun_name: "p2pnet0", peers: [],
    },
  };
}

async function settings(saved: AppSnapshot, handlers: Record<string, (...args: never[]) => unknown> = {}) {
  const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };
  const created = { ...identity, id: "a".repeat(32), name: "朋友网络-aaaaaa", creator_device: "我的电脑" };
  const api = {
    onCloseConfirmRequested: vi.fn(), onCloseIgnored: vi.fn(), onEngineChanged: vi.fn(),
    onEngineEvent: vi.fn(), onEngineInstanceChanged: vi.fn(), onEngineGap: vi.fn(),
    state: async () => saved, setWizardDirty: vi.fn(),
    createNetworkIdentity: vi.fn().mockResolvedValue(created),
    renameNetworkIdentity: vi.fn().mockResolvedValue({ ...identity, name: "新网络", creator_device: "台式机" }),
    ...handlers,
  };
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
  vi.doMock("./api", () => ({ api }));
  await import("./main");
  await vi.waitFor(() => expect(root.innerHTML).toContain("open-edit"));
  const handler = (name: string) => root.addEventListener.mock.calls.find(call => call[0] === name)![1];
  const click = (action: string, dataset: Record<string, string> = {}) => {
    expect(root.innerHTML).toContain(`data-action="${action}"`);
    handler("click")({ target: { closest: () => ({ dataset: { action, ...dataset } }) } });
  };
  const input = (field: string, value: string) => {
    class Input { dataset = { field }; value = value; }
    vi.stubGlobal("HTMLInputElement", Input);
    handler("input")({ target: new Input() });
  };
  return { root, api, click, input };
}

it("shows creator and editable network/device names for the selected identity", async () => {
  const { root, click } = await settings(snapshot());
  click("open-edit");
  expect(root.innerHTML).toContain("周末");
  expect(root.innerHTML).toContain("游戏电脑");
  expect(root.innerHTML).toContain(identity.creator_id);
  expect(root.innerHTML).toContain('data-field="identity-network-name"');
  expect(root.innerHTML).toContain('data-field="identity-device-name"');
  expect(root.innerHTML).toContain('data-action="create-network-identity"');
});

it("creates a network identity from settings and shows it", async () => {
  const { root, api, click } = await settings(snapshot());
  click("open-edit");
  click("create-network-identity");
  await vi.waitFor(() => expect(api.createNetworkIdentity).toHaveBeenCalledTimes(1));
  await vi.waitFor(() => expect(root.innerHTML).toContain("朋友网络-aaaaaa"));
  expect(root.innerHTML).toContain('data-field="identity-device-name"');
  expect(root.innerHTML).toContain("已创建网络身份");
});

it("renames the selected identity without changing its id", async () => {
  const { root, api, click, input } = await settings(snapshot());
  click("open-edit");
  input("identity-network-name", "新网络");
  input("identity-device-name", "台式机");
  click("save-network-identity");
  await vi.waitFor(() => expect(api.renameNetworkIdentity).toHaveBeenCalledWith(identity.id, "新网络", "台式机"));
  await vi.waitFor(() => expect(root.innerHTML).toContain("网络身份已保存"));
  expect(root.innerHTML).toContain("新网络");
  expect(root.innerHTML).toContain("台式机");
});

it("selects another identity and rejects an empty device name", async () => {
  const second = { ...identity, id: "b".repeat(32), name: "工作室", creator_device: "笔记本" };
  const { root, click, input } = await settings(snapshot([identity, second]));
  click("open-edit");
  click("select-network-identity", { identity: second.id });
  expect(root.innerHTML).toContain('value="工作室"');
  expect(root.innerHTML).toContain('value="笔记本"');
  input("identity-device-name", "  ");
  expect(root.innerHTML).toContain("设备名不能为空");
  expect(root.innerHTML).toMatch(/data-action="save-network-identity"[^>]*disabled/);
});

it("fails closed when the identity store is unreadable", async () => {
  const { root, click } = await settings(snapshot([], {
    code: "network.invalid", category: "config", message_zh: "网络身份记录无效", detail: null,
  }));
  click("open-edit");
  expect(root.innerHTML).toContain("网络身份记录无效");
  expect(root.innerHTML).not.toContain('data-action="save-network-identity"');
});

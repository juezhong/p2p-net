import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type ReservationRow } from "./model";

afterEach(() => vi.unstubAllGlobals());

it("reopens an inviter's review from settings without cancelling, submitting or sending early", async () => {
  const assigned = "10.77.0.5";
  const row: ReservationRow = {
    assigned, inviter: "10.77.0.1", state: "offered", session: "idle", epoch: "1",
    owner: true, persisted: true, pending_broadcast: true,
  };
  const saved: AppSnapshot = {
    phase: "configured", engine: stoppedEngine(), version: "test", data_dir: "D:\\net",
    default_data_dir: "D:\\net", data_dir_error: null, config_error: null, log_dir: "logs",
    local_display_name: null, offline_reservations: [row], reservations_error: null,
    config: { network_name: "我的网络", virtual_ip: row.inviter, role: "creator",
      peers: [], peer_count: 0, mtu: 1160, tun_name: "p2pnet0" },
  };
  const api = {
    onCloseConfirmRequested: vi.fn(), onCloseIgnored: vi.fn(), onEngineChanged: vi.fn(),
    onEngineEvent: vi.fn(), onEngineInstanceChanged: vi.fn(), onEngineGap: vi.fn(),
    state: async () => saved, setWizardDirty: vi.fn(), reviewMemberReceipt: async () => "offered",
    cancelMemberPairing: vi.fn(), cancelMemberReservation: vi.fn(), createMemberInvite: vi.fn(),
    ackMemberReceipt: vi.fn().mockResolvedValue({ offline: true, error: null, view: saved.engine,
      snapshot: { ...saved, offline_reservations: [{ ...row, state: "acknowledged", epoch: "2" }] } }),
  };
  const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };
  class Input { dataset = { field: "receipt-input" }; value = "p2pack1:AAAA"; }
  vi.stubGlobal("HTMLInputElement", Input);
  vi.stubGlobal("document", { querySelector: () => root });
  vi.doMock("./api", () => ({ api }));
  await import("./main");
  await vi.waitFor(() => expect(root.innerHTML).toContain("open-edit"));
  const handler = (name: string) => root.addEventListener.mock.calls.find(call => call[0] === name)![1];
  const click = (action: string) => {
    expect(root.innerHTML).toContain(`data-action="${action}"`);
    handler("click")({ target: { closest: () => ({ dataset: { action, assigned } }) } });
  };
  const reopen = () => {
    click("open-edit");
    click("invitation-manager");
    click("select-reservation");
  };
  reopen();
  click("paste-receipt");
  handler("input")({ target: new Input() });
  click("review-receipt");
  await vi.waitFor(() => expect(root.innerHTML).toContain("accept-receipt"));
  click("invitation-manager");
  click("select-reservation");
  expect(root.innerHTML).toContain("p2pack1:AAAA");
  click("finish-add-member");
  click("open-edit");
  click("cancel-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("open-edit"));
  reopen();
  expect(root.innerHTML).toContain("p2pack1:AAAA");
  expect(api.ackMemberReceipt).not.toHaveBeenCalled();
  click("accept-receipt");
  await vi.waitFor(() => expect(root.innerHTML).toContain("create-connection-invite"));
  click("finish-add-member");
  reopen();
  expect(root.innerHTML).toContain("create-connection-invite");
  expect(api.ackMemberReceipt.mock.calls).toEqual([["p2pack1:AAAA", assigned]]);
  expect(api.cancelMemberPairing).not.toHaveBeenCalled();
  expect(api.cancelMemberReservation).not.toHaveBeenCalled();
  expect(api.createMemberInvite).not.toHaveBeenCalled();
});

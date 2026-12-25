import { afterEach, expect, it, vi } from "vitest";
import { stoppedEngine, type AppSnapshot, type ReservationRow } from "./model";

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules(); });

it.each(["manage-invites", "invite-device", "paste-connection"])("reopens a review from %s without cancelling, submitting or sending early", async entry => {
  const field = entry === "invite-device" ? "receipt-input" : "exchange";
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
    state: vi.fn().mockResolvedValueOnce(field === "exchange" ? saved : { ...saved, offline_reservations: [] })
      .mockResolvedValue(saved),
    reserveMember: async () => ({ view: saved.engine, offline: true, snapshot: saved,
      assigned, credential: "p2pjoin1:AAAA", error: null }),
    setWizardDirty: vi.fn(), reviewMemberReceipt: vi.fn().mockResolvedValue("offered"),
    cancelMemberPairing: vi.fn(), cancelMemberReservation: vi.fn(), createMemberInvite: vi.fn(),
    ackMemberReceipt: vi.fn().mockResolvedValue({ offline: true, error: null, view: saved.engine,
      snapshot: { ...saved, offline_reservations: [{ ...row, state: "acknowledged", epoch: "2" }] } }),
  };
  const root = { innerHTML: "", querySelector: () => null, addEventListener: vi.fn() };
  const receipt = "p2pack1:AQEFMDEyMzQ1NjdBQkNERUZHSA";
  class Input { dataset = { field: "exchange" }; value = ` ${receipt}\n`; }
  vi.stubGlobal("HTMLInputElement", Input);
  const writeText = vi.fn();
  const readText = vi.fn().mockResolvedValue(` ${receipt}\n`);
  vi.stubGlobal("navigator", { clipboard: { writeText, readText } });
  vi.stubGlobal("document", { querySelector: () => root, addEventListener: vi.fn() });
  vi.stubGlobal("window", { setTimeout: vi.fn(), addEventListener: vi.fn() });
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
  handler("click")({ target: { closest: () => ({ dataset: { action: entry } }) } });
  if (field === "receipt-input") {
    click("reserve-new");
    await vi.waitFor(() => expect(root.innerHTML).toContain("copy-output"));
    click("copy-output");
    expect(writeText).toHaveBeenCalledWith("p2pjoin1:AAAA");
    expect(root.innerHTML.indexOf('data-field="receipt-input"')).toBeLessThan(root.innerHTML.indexOf("copy-output"));
  }
  expect(root.innerHTML).toContain(`data-field="${field}"`);
  expect(readText).not.toHaveBeenCalled();
  if (field === "receipt-input") {
    click("paste-text");
    await vi.waitFor(() => expect(root.innerHTML).toContain(receipt));
  } else {
    handler("input")({ target: new Input() });
  }
  expect(root.innerHTML).toContain('data-action="review-receipt"');
  expect(api.reviewMemberReceipt).not.toHaveBeenCalled();
  click("invitation-manager");
  const stale = new Input();
  stale.value = receipt.replace("MDEy", "QUJD");
  handler("input")({ target: stale });
  expect(root.innerHTML).not.toContain('data-action="review-receipt"');
  click("select-reservation");
  expect(root.innerHTML).toContain(receipt);
  click("finish-add-member");
  click("open-edit");
  click("cancel-edit");
  await vi.waitFor(() => expect(root.innerHTML).toContain("open-edit"));
  reopen();
  expect(root.innerHTML).toContain(receipt);
  expect(api.ackMemberReceipt).not.toHaveBeenCalled();
  click("review-receipt");
  click("review-receipt");
  await vi.waitFor(() => expect(root.innerHTML).toContain("create-connection-invite"));
  click("finish-add-member");
  reopen();
  expect(root.innerHTML).toContain("create-connection-invite");
  expect(api.ackMemberReceipt.mock.calls).toEqual([[receipt, assigned]]);
  expect(api.reviewMemberReceipt.mock.calls).toEqual([[receipt, assigned]]);
  expect(api.cancelMemberPairing).not.toHaveBeenCalled();
  expect(api.cancelMemberReservation).not.toHaveBeenCalled();
  expect(api.createMemberInvite).not.toHaveBeenCalled();
});

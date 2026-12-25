import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";

import type {
  AppSnapshot,
  CloseKind,
  DataDirCheck,
  Diagnostics,
  EngineView,
  JoinOutcome,
  JoinPreview,
  NetworkIdentitySummary,
  UiError,
} from "./model";

/** Payload of `close-confirm-requested`. */
export interface CloseConfirmPayload {
  kind: CloseKind;
  title: string;
  message: string;
}

/** Payload of `engine-event` / `engine-gap` / `engine-instance-changed`. */
export interface EngineEventPayload {
  instance_id: string;
  seq: string;
  event: unknown;
}

/** Result of one add-member/pairing command. */
export interface PairingCommandResponse {
  view: EngineView;
  error: UiError | null;
  retryable: boolean;
  /** The command ran against local files while the engine was stopped. */
  offline: boolean;
  /** One-time `p2pjoin1:` credential from an offline reserve. */
  credential: string | null;
  /** Address allocated by an offline reserve. */
  assigned: string | null;
  /** Updated snapshot from the offline path. */
  snapshot: AppSnapshot | null;
}

/** Result of writing a diagnostics ZIP. */
export interface ExportReport {
  path: string;
  entries: number;
  bytes: number;
}

/** Outcome of a clipboard-permission reset (ticket 040). */
export type ClipboardResetOutcome = "Reset" | "Unsupported";

/** Typed wrappers around the Tauri commands (snake_case argument rename). */
export const api = {
  state(): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("get_app_state");
  },

  validateDataDir(path: string): Promise<DataDirCheck> {
    return invoke<DataDirCheck>("validate_data_dir", { path });
  },

  confirmDataDir(path: string): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("confirm_data_dir", { path });
  },

  createNetwork(
    networkName: string,
    displayName: string,
    address: string,
  ): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("create_network", {
      network_name: networkName,
      display_name: displayName,
      address,
    });
  },

  previewJoin(credential: string): Promise<JoinPreview> {
    return invoke<JoinPreview>("preview_join", { credential });
  },

  joinNetwork(credential: string, displayName: string): Promise<JoinOutcome> {
    return invoke<JoinOutcome>("join_network", {
      credential,
      display_name: displayName,
    });
  },

  saveSettings(network_name: string, display_name: string, personal_note: string): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("save_settings", { network_name, display_name, personal_note });
  },

  createNetworkIdentity(): Promise<NetworkIdentitySummary> {
    return invoke<NetworkIdentitySummary>("create_network_identity");
  },

  renameNetworkIdentity(
    networkId: string,
    networkName: string,
    deviceName: string,
  ): Promise<NetworkIdentitySummary> {
    return invoke<NetworkIdentitySummary>("rename_network_identity", {
      network_id: networkId,
      network_name: networkName,
      device_name: deviceName,
    });
  },

  listNetworkIdentities(): Promise<NetworkIdentitySummary[]> {
    return invoke<NetworkIdentitySummary[]>("list_network_identities");
  },

  deleteConfig(): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("delete_config");
  },

  diagnostics(): Promise<Diagnostics> {
    return invoke<Diagnostics>("get_diagnostics");
  },

  recoverSession(): Promise<EngineView> {
    return invoke<EngineView>("recover_session");
  },

  exportDiagnostics(destination: string): Promise<ExportReport> {
    return invoke<ExportReport>("export_diagnostics", { destination });
  },

  clearReservations(): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("clear_reservations");
  },

  resetClipboardPermission(): Promise<ClipboardResetOutcome> {
    return invoke<ClipboardResetOutcome>("reset_clipboard_permission");
  },

  startNetwork(): Promise<EngineView> {
    return invoke<EngineView>("start_network");
  },

  stopNetwork(): Promise<EngineView> {
    return invoke<EngineView>("stop_network");
  },

  dismissEngineNotice(): Promise<EngineView> {
    return invoke<EngineView>("dismiss_engine_notice");
  },

  setWizardDirty(dirty: boolean): Promise<void> {
    return invoke<void>("set_wizard_dirty", { dirty });
  },

  refreshEngineStatus(): Promise<EngineView> {
    return invoke<EngineView>("refresh_engine_status");
  },

  reserveMember(mode: "bare" | "new" | `at:${string}`): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("reserve_member", { mode });
  },

  reviewMemberReceipt(receipt: string, reservation: string): Promise<"offered" | "acknowledged"> {
    return invoke("review_member_receipt", { receipt, reservation });
  },

  ackMemberReceipt(
    receipt: string,
    reservation: string,
  ): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("ack_member_receipt", {
      receipt,
      reservation,
    });
  },

  createMemberInvite(peer: string): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("create_member_invite", { peer });
  },

  joinMemberInvite(invite: string): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("join_member_invite", { invite });
  },

  submitMemberReply(
    peer: string,
    reply: string,
  ): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("submit_member_reply", {
      peer,
      reply,
    });
  },

  cancelMemberPairing(peer: string): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("cancel_member_pairing", { peer });
  },

  cancelMemberReservation(peer: string, epoch: string): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("cancel_member_reservation", { peer, epoch });
  },

  disconnectPeer(peer: string): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("disconnect_peer", { peer });
  },

  disconnectAllPeers(): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("disconnect_all_peers");
  },

  confirmClose(): Promise<void> {
    return invoke<void>("confirm_close");
  },

  quit(): Promise<void> {
    return invoke<void>("quit_app");
  },

  async pickDirectory(defaultPath: string): Promise<string | null> {
    const picked = await open({
      directory: true,
      multiple: false,
      defaultPath,
      title: "选择数据目录",
    });
    return typeof picked === "string" ? picked : null;
  },

  async pickDiagnosticsPath(): Promise<string | null> {
    const stamp = new Date()
      .toISOString()
      .replace(/[:.]/g, "-")
      .slice(0, 19);
    const picked = await save({
      title: "导出诊断包",
      defaultPath: `p2p-net-diagnostics-${stamp}.zip`,
      filters: [{ name: "ZIP", extensions: ["zip"] }],
    });
    return typeof picked === "string" ? picked : null;
  },

  onCloseConfirmRequested(
    handler: (payload: CloseConfirmPayload) => void,
  ): Promise<UnlistenFn> {
    return listen<CloseConfirmPayload>("close-confirm-requested", (event) =>
      handler(event.payload),
    );
  },

  onCloseIgnored(handler: () => void): Promise<UnlistenFn> {
    return listen("close-ignored", () => handler());
  },

  onEngineChanged(handler: (view: EngineView) => void): Promise<UnlistenFn> {
    return listen<EngineView>("engine-changed", (event) =>
      handler(event.payload),
    );
  },

  onEngineEvent(
    handler: (payload: EngineEventPayload) => void,
  ): Promise<UnlistenFn> {
    return listen<EngineEventPayload>("engine-event", (event) =>
      handler(event.payload),
    );
  },

  onEngineGap(handler: () => void): Promise<UnlistenFn> {
    return listen("engine-gap", () => handler());
  },

  onEngineInstanceChanged(handler: () => void): Promise<UnlistenFn> {
    return listen("engine-instance-changed", () => handler());
  },
};

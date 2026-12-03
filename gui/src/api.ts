import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

import type {
  AppSnapshot,
  CloseKind,
  DataDirCheck,
  Diagnostics,
  EngineView,
  JoinOutcome,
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
  seq: string;
  event: unknown;
}

/** Result of one add-member/pairing command. */
export interface PairingCommandResponse {
  view: EngineView;
  error: UiError | null;
  retryable: boolean;
}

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
  ): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("create_network", {
      network_name: networkName,
      display_name: displayName,
    });
  },

  joinNetwork(credential: string, displayName: string): Promise<JoinOutcome> {
    return invoke<JoinOutcome>("join_network", {
      credential,
      display_name: displayName,
    });
  },

  renamePeer(peer: string, label: string): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("rename_peer", { peer, label });
  },

  setLocalDisplayName(name: string): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("set_local_display_name", { name });
  },

  deleteConfig(): Promise<AppSnapshot> {
    return invoke<AppSnapshot>("delete_config");
  },

  diagnostics(): Promise<Diagnostics> {
    return invoke<Diagnostics>("get_diagnostics");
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

  reserveMember(mode: "bare" | "new"): Promise<PairingCommandResponse> {
    return invoke<PairingCommandResponse>("reserve_member", { mode });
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

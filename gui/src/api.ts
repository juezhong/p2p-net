import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

import type {
  AppSnapshot,
  DataDirCheck,
  Diagnostics,
  JoinOutcome,
} from "./model";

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

  setWizardDirty(dirty: boolean): Promise<void> {
    return invoke<void>("set_wizard_dirty", { dirty });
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

  onCloseConfirmRequested(handler: () => void): Promise<UnlistenFn> {
    return listen("close-confirm-requested", () => handler());
  },
};

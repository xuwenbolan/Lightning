// The LAN bridge, phones and the phone outbox.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri } from "./runtime.ts";
import type {
  BridgeStatus,
  IosSetup,
  OutboxItem,
  PairLink,
  PhonePairing,
  ShortcutCredentials,
} from "./types.ts";

export const phoneApi = {
  queueForPhone(deviceId: string, paths: string[]): Promise<OutboxItem[]> {
    return call<OutboxItem[]>("queue_for_phone", { deviceId, paths });
  },
  async listOutbox(): Promise<OutboxItem[]> {
    if (!isTauri()) return [];
    return invoke<OutboxItem[]>("list_outbox");
  },
  removeOutboxItem(id: string): Promise<boolean> {
    return call<boolean>("remove_outbox_item", { id });
  },

  // The LAN bridge and phones.
  async getBridgeStatus(): Promise<BridgeStatus> {
    if (!isTauri()) return { state: "idle" };
    return invoke<BridgeStatus>("get_bridge_status");
  },
  restartBridge(): Promise<BridgeStatus> {
    return call<BridgeStatus>("restart_bridge");
  },
  /** A one-time code for a new phone; `phone_pairing` says how it ended. Blank name = the phone's. */
  startPhonePairing(name: string, platform: "ios" | "android"): Promise<PhonePairing> {
    return call<PhonePairing>("start_phone_pairing", { name, platform });
  },
  /** A new code for a paired phone whose page no longer reaches this desktop. */
  relinkPhone(deviceId: string): Promise<PhonePairing> {
    return call<PhonePairing>("relink_phone", { deviceId });
  },
  cancelPhonePairing(pairingId: string): Promise<boolean> {
    return call<boolean>("cancel_phone_pairing", { pairingId });
  },
  /** Credentials for an iOS Shortcut, shown once; the phone exists from now on. */
  createShortcutCredentials(name: string): Promise<ShortcutCredentials> {
    return call<ShortcutCredentials>("create_shortcut_credentials", { name });
  },
  /** Open the iPhone setup guide; it keeps the LAN service listening until closed. */
  startIosSetup(): Promise<IosSetup> {
    return call<IosSetup>("start_ios_setup");
  },
  cancelIosSetup(setupId: string): Promise<boolean> {
    return call<boolean>("cancel_ios_setup", { setupId });
  },
  /** Links to the phone page without any secret ("open on phone"). */
  phonePageLinks(): Promise<PairLink[]> {
    return call<PairLink[]>("phone_page_links");
  },
  /** Remove every queued phone file that was downloaded; resolves with how many. */
  clearDownloadedOutbox(): Promise<number> {
    return call<number>("clear_downloaded_outbox");
  },
};

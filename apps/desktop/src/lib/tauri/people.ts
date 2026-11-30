// Devices, People, presence and invites.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri } from "./runtime.ts";
import type { Contact, ContactPresence, DevicePresence, Invite, InviteDetails, PairKind, PairedPeer, TrustedDevice } from "./types.ts";

export const peopleApi = {
  async listDevices(): Promise<TrustedDevice[]> {
    if (!isTauri()) return [];
    return invoke<TrustedDevice[]>("list_devices");
  },
  removeDevice(id: string): Promise<boolean> {
    return call<boolean>("remove_device", { id });
  },
  /** Change a device's options; resolves with the device as stored. */
  updateDeviceOptions(
    id: string,
    autoAcceptFiles: boolean,
    syncClipboard: boolean,
  ): Promise<TrustedDevice> {
    return call<TrustedDevice>("update_device_options", { id, autoAcceptFiles, syncClipboard });
  },
  async listDevicePresence(): Promise<DevicePresence[]> {
    if (!isTauri()) return [];
    return invoke<DevicePresence[]>("list_device_presence");
  },
  /** Ping every desktop now (up to 5 s for one that is unreachable) and report. */
  async refreshDevicePresence(): Promise<DevicePresence[]> {
    if (!isTauri()) return [];
    return invoke<DevicePresence[]>("refresh_device_presence");
  },
  async listContactPresence(): Promise<ContactPresence[]> {
    if (!isTauri()) return [];
    return invoke<ContactPresence[]>("list_contact_presence");
  },

  // Invites: adding a device (or, later, a person).
  /** One use, ten minutes, while this app runs. */
  createInvite(kind: PairKind): Promise<Invite> {
    return call<Invite>("create_invite", { kind });
  },
  cancelInvite(id: string): Promise<boolean> {
    return call<boolean>("cancel_invite", { id });
  },
  inspectInvite(uri: string): Promise<InviteDetails> {
    return call<InviteDetails>("inspect_invite", { uri });
  },
  /** Ask the inviter (whose app must be running) and store them here on its yes. */
  acceptInvite(uri: string): Promise<PairedPeer> {
    return call<PairedPeer>("accept_invite", { uri });
  },

  // People.
  async listContacts(): Promise<Contact[]> {
    if (!isTauri()) return [];
    return invoke<Contact[]>("list_contacts");
  },
  addContact(id: string): Promise<Contact> {
    return call<Contact>("add_contact", { id });
  },
  renameContact(id: string, name: string): Promise<Contact> {
    return call<Contact>("rename_contact", { id, name });
  },
  setContactAutoAccept(id: string, autoAccept: boolean): Promise<Contact> {
    return call<Contact>("set_contact_auto_accept", { id, autoAccept });
  },
  blockContact(id: string): Promise<Contact> {
    return call<Contact>("block_contact", { id });
  },
  removeContact(id: string): Promise<boolean> {
    return call<boolean>("remove_contact", { id });
  },
};

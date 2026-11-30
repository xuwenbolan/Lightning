// Direct sends and requests.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri } from "./runtime.ts";
import type { Contact, IncomingOffer, OutgoingOffer, ShareRecord } from "./types.ts";

export const offersApi = {
  /** Send to one of the user's desktops; `offers_updated` events follow the send from there. */
  sendToDevice(deviceId: string, paths: string[]): Promise<OutgoingOffer> {
    return call<OutgoingOffer>("send_to_device", { deviceId, paths });
  },
  /** Send to a person: they get a request. */
  sendToContact(contactId: string, paths: string[]): Promise<OutgoingOffer> {
    return call<OutgoingOffer>("send_to_contact", { contactId, paths });
  },

  // Direct sends and requests.
  async listOutgoingOffers(): Promise<OutgoingOffer[]> {
    if (!isTauri()) return [];
    return invoke<OutgoingOffer[]>("list_outgoing_offers");
  },
  async listIncomingOffers(): Promise<IncomingOffer[]> {
    if (!isTauri()) return [];
    return invoke<IncomingOffer[]>("list_incoming_offers");
  },
  cancelOffer(id: string): Promise<OutgoingOffer> {
    return call<OutgoingOffer>("cancel_offer", { id });
  },
  /** Turn a send that is not getting through into a link. */
  copyLinkInstead(id: string): Promise<ShareRecord> {
    return call<ShareRecord>("copy_link_instead", { id });
  },
  /** Download a request into the download folder (in the background). */
  acceptOffer(id: string): Promise<IncomingOffer> {
    return call<IncomingOffer>("accept_offer", { id });
  },
  ignoreOffer(id: string): Promise<IncomingOffer> {
    return call<IncomingOffer>("ignore_offer", { id });
  },
  blockOfferSender(id: string): Promise<Contact> {
    return call<Contact>("block_offer_sender", { id });
  },
  /**
   * Bring the main window up from a quick window; with `offerId`, with that request in its
   * request bar and focused (the same as clicking its notification).
   */
  showMainWindow(offerId?: string): Promise<void> {
    return call<void>("show_main_window", { offerId: offerId ?? null });
  },
};

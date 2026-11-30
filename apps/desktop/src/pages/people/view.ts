// What the Devices & People page shows, kept above the page (in MainWindow) so it survives a
// visit elsewhere, and the sheets that open from any page (⌘N, ⇧⌘N, a pasted invite).
// Relative imports with extensions: `people.test.mjs` loads this file under plain Node.
import { fmt, type Dictionary } from "../../lib/i18n/index.ts";
import type {
  AppEvent,
  IosSetup,
  PhonePairing,
  ShortcutCredentials,
  TrustedDevice,
} from "../../lib/tauri/types.ts";

export type PeopleSelection =
  | { kind: "self"; focus?: boolean }
  | { kind: "device"; id: string; focus?: boolean }
  | { kind: "person"; id: string; focus?: boolean }
  /** The People section while it has nobody: what People are for and how to invite. */
  | { kind: "people-empty"; focus?: boolean };

export type PeopleSheet =
  /** An invite of this device's: for a person, or for one of the user's devices (a computer
   *  by invite, a phone by its pairing code). */
  | { kind: "invite"; invite: "person" | "device"; segment: "computer" | "phone" }
  /** Someone else's invite: typed, pasted into the field or pasted anywhere (`code`). */
  | { kind: "enter"; code: string };

/** The iPhone setup guide (Add Device › Phone › iPhone › Add iOS Shortcuts) while it is open. */
export interface IosSetupView {
  setup: IosSetup;
  /** What the new iPhone is called; blank: the core's default. */
  name: string;
  /** Made in step 5, shown only here. */
  credentials: ShortcutCredentials | null;
  /** The Shortcuts used `credentials` for the first time (`phone_first_seen`). */
  connected: boolean;
  /**
   * Step 3: a pairing code for the web page on the `.local` origin the Home Screen icon
   * opens (browser storage is per origin, so a page paired by IP address is not paired
   * there). An ordinary new-phone code: the page becomes its own phone device, separate
   * from the Shortcuts' one. `paired` is the name it was added as.
   */
  page: { code: PhonePairing; expired: boolean; paired: string | null } | null;
}

export interface PeopleView {
  /** `null`: nothing chosen yet (the first device, else the first person). */
  selection: PeopleSelection | null;
  sheet: PeopleSheet | null;
  /** The phone pairing code on screen, the name it was asked for, and whether it ran out. */
  pairing: { code: PhonePairing; name: string; expired: boolean } | null;
  /** Credentials made for an iOS Shortcut. Shown once. */
  shortcut: ShortcutCredentials | null;
  /** The iPhone setup guide, shown in the device invite sheet in place of the phone pairing. */
  ios: IosSetupView | null;
  /** Bumped by F2 on a person's row: their detail starts renaming. */
  renameTick: number;
}

export const INITIAL_PEOPLE_VIEW: PeopleView = {
  selection: null,
  sheet: null,
  pairing: null,
  shortcut: null,
  ios: null,
  renameTick: 0,
};

/**
 * The view with `sheet` open in place of whatever sheet is open now (`null`: none). A phone
 * pairing code the old sheet showed goes with it: `withdraw` is its id, to cancel it in the
 * core. An iPhone setup guide it showed closes too: `closeIos` is the guide's id and the id of
 * its Home Screen page code if one is still open. Asking for the invite sheet already open
 * (⇧⌘N on it) changes nothing.
 */
export function replaceSheet(
  view: PeopleView,
  sheet: PeopleSheet | null,
): {
  patch: Partial<PeopleView>;
  withdraw: string | null;
  closeIos: { setupId: string; pageCode: string | null } | null;
} {
  const open = view.sheet;
  if (sheet && open && sheet.kind === "invite" && open.kind === "invite" && sheet.invite === open.invite) {
    return { patch: {}, withdraw: null, closeIos: null };
  }
  const { pairing, ios } = view;
  return {
    patch: { sheet, pairing: null, shortcut: null, ios: null },
    withdraw: pairing && !pairing.expired ? pairing.code.pairing_id : null,
    closeIos: ios ? { setupId: ios.setup.setup_id, pageCode: openPageCode(ios) } : null,
  };
}

/** The guide's Home Screen page code, while it can still be used. */
export function openPageCode(ios: IosSetupView): string | null {
  const page = ios.page;
  return page && !page.expired && !page.paired ? page.code.pairing_id : null;
}

/** Same place, ignoring whether focus should follow. */
export function sameSelection(a: PeopleSelection | null, b: PeopleSelection | null): boolean {
  if (!a || !b || a.kind !== b.kind) return false;
  return !("id" in a) || a.id === (b as { id: string }).id;
}

/**
 * How the phone pairing code on screen ended, from a core event: the view without it, the
 * device it added (to show it) and what to announce. The iPhone setup guide hears of its
 * Home Screen page code and of the Shortcuts' first contact the same way. `null` when the
 * event is not about any of them.
 */
export function peopleViewAfter(
  view: PeopleView,
  event: AppEvent,
  t: Dictionary,
): { patch: Partial<PeopleView>; added?: TrustedDevice; message?: string } | null {
  const ios = view.ios;
  // The guide's code for the Home Screen page: the guide stays open, so no `added` (which
  // would close the sheet and show the device instead); the device list hears of it anyway.
  const page = ios?.page;
  if (event.event === "phone_pairing" && ios && page?.code.pairing_id === event.pairing_id) {
    const { outcome } = event;
    switch (outcome.state) {
      case "paired":
        return {
          patch: { ios: { ...ios, page: { ...page, paired: outcome.device.name } } },
          message: fmt(t.pairConnected, { name: outcome.device.name }),
        };
      case "expired":
        return { patch: { ios: { ...ios, page: { ...page, expired: true } } } };
      case "cancelled":
      case "replaced":
        return { patch: { ios: { ...ios, page: null } } };
    }
  }
  if (
    event.event === "phone_first_seen" &&
    ios?.credentials?.device.id === event.device_id &&
    !ios.connected
  ) {
    return {
      patch: { ios: { ...ios, connected: true } },
      message: fmt(t.iosConnectedNote, { name: ios.credentials.device.name }),
    };
  }
  if (event.event !== "phone_pairing" || view.pairing?.code.pairing_id !== event.pairing_id) {
    return null;
  }
  const { outcome } = event;
  switch (outcome.state) {
    case "paired":
      return {
        patch: { pairing: null, sheet: null },
        added: outcome.device,
        message: fmt(t.pairConnected, { name: outcome.device.name }),
      };
    case "expired":
      return { patch: { pairing: { ...view.pairing, expired: true } }, message: t.pairExpired };
    // Withdrawn here, or replaced by a newer code that is already on screen.
    case "cancelled":
    case "replaced":
      return { patch: { pairing: null } };
  }
}

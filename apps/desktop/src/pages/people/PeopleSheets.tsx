import { useTauriEvent } from "@/lib/hooks";
import { announce } from "@/lib/announce";
import { type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { api, type PairedPeer } from "@/lib/tauri";
import type { CoreData } from "@/state/core-data";
import type { PeopleData } from "@/state/people";
import { EnterInviteSheet } from "./EnterInviteSheet";
import { InviteSheet } from "./InviteSheet";
import { peopleViewAfter, replaceSheet, type PeopleView } from "./view";

/**
 * The invite sheets, above whatever page is showing: ⌘N, ⇧⌘N and a pasted invite open them
 * from anywhere. Whoever gets added is selected on Devices & People (`onShow`).
 */
export function PeopleSheets({
  t,
  locale,
  view,
  onViewChange,
  data,
  people,
  onShow,
  onOpenShareLink,
  onOpenBridgeSettings,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  view: PeopleView;
  onViewChange: (patch: Partial<PeopleView>) => void;
  data: CoreData;
  people: PeopleData;
  /** Show this device or person on Devices & People, focused. */
  onShow: (peer: PairedPeer) => void;
  onOpenShareLink: (link: string) => void;
  onOpenBridgeSettings: () => void;
}) {
  // A phone pairing code on screen ended (used, expired): show the phone it added.
  useTauriEvent(api.onCoreEvent, (ev) => {
    const ended = peopleViewAfter(view, ev, t);
    if (!ended) return;
    if (ended.message) announce(ended.message);
    onViewChange(ended.patch);
    if (ended.added) {
      data.deviceChanged(ended.added);
      onShow({ kind: "device", ...ended.added });
    }
  });

  const { sheet } = view;
  if (!sheet) return null;

  const close = () => {
    // A pairing code nobody used is withdrawn with the sheet that showed it.
    const replaced = replaceSheet(view, null);
    withdrawReplaced(replaced);
    onViewChange(replaced.patch);
  };
  const added = (peer: PairedPeer) => {
    if (peer.kind === "device") {
      const { kind: _kind, ...device } = peer;
      data.deviceChanged(device);
    } else {
      const { kind: _kind, ...contact } = peer;
      people.contactChanged(contact);
    }
    onShow(peer);
  };

  if (sheet.kind === "invite") {
    return (
      <InviteSheet
        // A new kind of invite is a new sheet.
        key={sheet.invite}
        t={t}
        locale={locale}
        sheet={sheet}
        view={view}
        onViewChange={onViewChange}
        bridge={data.bridge}
        data={data}
        onClose={close}
        onAdded={added}
        onOpenBridgeSettings={() => {
          close();
          onOpenBridgeSettings();
        }}
      />
    );
  }
  return (
    <EnterInviteSheet
      key={sheet.code}
      t={t}
      code={sheet.code}
      onClose={close}
      onAccepted={(peer) => {
        close();
        added(peer);
      }}
      onShow={(peer) => {
        close();
        onShow(peer);
      }}
      onOpenShareLink={onOpenShareLink}
    />
  );
}

/** What a closed or replaced sheet leaves behind in the core: an unused phone pairing code,
 *  and an open iPhone setup guide with its Home Screen page code. */
export function withdrawReplaced({ withdraw, closeIos }: ReturnType<typeof replaceSheet>): void {
  if (withdraw) void api.cancelPhonePairing(withdraw).catch(() => {});
  if (closeIos) {
    if (closeIos.pageCode) void api.cancelPhonePairing(closeIos.pageCode).catch(() => {});
    void api.cancelIosSetup(closeIos.setupId).catch(() => {});
  }
}

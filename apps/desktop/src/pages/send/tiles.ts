// What a send tile shows and offers, the same on the Transfer page and in Quick Send.
import type { MenuItem } from "@/components/ui/Menu";
import { fmt, type Dictionary } from "@/lib/i18n";
import type { OutgoingOffer } from "@/lib/tauri";
import { isLiveSend, targetName, type SendTarget } from "@/state/requests-model";

/** The tile's context menu (design-w2 4.2). */
export function tileMenu(
  t: Dictionary,
  target: SendTarget,
  send: OutgoingOffer | undefined,
  actions: {
    sendFiles: () => void;
    cancel: (send: OutgoingOffer) => void;
    copyLink: (send: OutgoingOffer) => void;
    show?: () => void;
  },
): MenuItem[] {
  const name = targetName(target);
  const items: MenuItem[] = [
    { id: "send", label: t.menuSendFiles, onSelect: actions.sendFiles },
  ];
  if (send && isLiveSend(send)) {
    items.push({
      id: "cancel",
      label: fmt(t.menuCancelSend, { name }),
      onSelect: () => actions.cancel(send),
    });
  }
  if (send && (send.state === "queued" || send.state === "waiting" || send.state === "refused")) {
    items.push({ id: "link", label: t.menuCopyLink, onSelect: () => actions.copyLink(send) });
  }
  if (actions.show) {
    items.push("separator", { id: "show", label: fmt(t.menuShow, { name }), onSelect: actions.show });
  }
  return items;
}

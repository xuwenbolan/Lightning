import { useEffect, useState } from "react";
import { ErrorText } from "@/components/ErrorText";
import { PushButton, Segmented, StatusText, tabId, Toolbar } from "@/components/ui/primitives";
import { pickPaths } from "@/lib/files";
import { useLatest } from "@/lib/hooks";
import { dictionaries, fmt, plural, type SupportedLocale } from "@/lib/i18n";
import { shareRequest } from "@/lib/share-request";
import type {
  Contact,
  ContactPresence,
  DevicePresence,
  OutgoingOffer,
  TransferProgressEvent,
  TrustedDevice,
} from "@/lib/tauri";
import { isImeEnter, isMod, shortcut } from "@/lib/utils";
import type { SendTarget } from "@/state/requests-model";
import type { RequestCenter } from "@/state/requests";
import type { TransferSession } from "@/state/transfer";
import { readTicketField, ReceiveTab, RECEIVE_SUBMIT_ID } from "./send/ReceiveTab";
import { PICK_FILES_ID, SendTab } from "./send/SendTab";

const PANEL_ID = "transfer-panel";

/**
 * The Transfer page: Send and Receive. It only renders the transfer session, which MainWindow
 * owns, so nothing here is lost when another page is shown.
 */
export function SendPage({
  locale,
  session,
  downloadDir,
  platform,
  devices,
  presence,
  contacts,
  contactPresence,
  outgoing,
  requests,
  transfers,
  onShowPeer,
  onInvitePerson,
  cloudConfigured,
  dropHover,
  onAddDevice,
  onAddDeviceCode,
  onCloudSetup,
}: {
  locale: SupportedLocale;
  session: TransferSession;
  downloadDir: string;
  platform: string;
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
  contacts: Contact[];
  contactPresence: Record<string, ContactPresence>;
  outgoing: OutgoingOffer[];
  requests: RequestCenter;
  transfers: readonly TransferProgressEvent[];
  onShowPeer: (target: SendTarget) => void;
  onInvitePerson: () => void;
  cloudConfigured: boolean;
  /** Files are dragged over the window: `null` anywhere, or the drop target under them. */
  dropHover: string | null | undefined;
  onAddDevice: () => void;
  onAddDeviceCode: (code: string) => void;
  onCloudSetup: () => void;
}) {
  const t = dictionaries[locale];
  const [scrolled, setScrolled] = useState(false);
  const { tab, items } = session;

  const viaCloud = session.options.mode === "open_list_archive";
  const needsCloud = viaCloud && !cloudConfigured;
  const request = shareRequest(
    items.map((item) => item.path),
    session.options,
  );
  const canCreate = request !== null && !needsCloud && !session.creating;

  const field = readTicketField(session.ticket);
  const alreadyRunning =
    field.link !== null &&
    session.receives.some((job) => job.link === field.link && job.state === "running");
  const canReceive =
    session.ticket.trim() !== "" &&
    // A device code is explained in the form, with the way to the page that takes it.
    field.deviceCode === null &&
    !alreadyRunning &&
    !(field.passwordRequired && session.ticketPassword.trim() === "");
  const runningReceives = session.receives.filter((job) => job.state === "running").length;

  async function pick(folder: boolean) {
    session.addItems(await pickPaths(folder));
  }
  /** Put the "link ready" banner away. Focus was on its Copy button; hand it to the picker. */
  function dismissCreated() {
    session.dismissCreated();
    // After the banner has left the page.
    requestAnimationFrame(() => document.getElementById(PICK_FILES_ID)?.focus());
  }

  // Keyboard-first: ⌘O / ⇧⌘O add files or a folder, ⌘↩ runs the default action, Esc dismisses
  // the "share ready" banner. A ref keeps the listener stable while reading the latest state.
  const keys = useLatest({ session, pick, dismissCreated, canCreate, canReceive });
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      const now = keys.current;
      if (isMod(e) && !e.altKey && e.key.toLowerCase() === "o") {
        e.preventDefault();
        now.session.setTab("send");
        void now.pick(e.shiftKey);
      } else if (isMod(e) && e.key === "Enter" && !isImeEnter(e)) {
        e.preventDefault();
        if (now.session.tab === "send") {
          if (now.canCreate) void now.session.createLink();
        } else if (now.canReceive) {
          now.session.receive();
        }
      } else if (e.key === "Escape" && now.session.created && now.session.tab === "send") {
        now.dismissCreated();
      }
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [keys]);

  let status: React.ReactNode = null;
  if (tab === "send") {
    if (session.sendProblem) {
      status = <ErrorText t={t} problem={session.sendProblem} />;
    } else if (items.length > 0 && needsCloud) {
      status = <StatusText>{t.cloudSetupNeeded}</StatusText>;
    } else if (items.length > 0 && request === null) {
      // Why the default button is off, also while the options that hold the field are folded.
      status = <StatusText tone="danger">{t.limitDownloadsInvalid}</StatusText>;
    } else if (items.length > 0) {
      status = <StatusText>{fmt(t.itemsSelected, { n: items.length })}</StatusText>;
    }
  } else if (session.ticketProblem) {
    status = <ErrorText t={t} problem={session.ticketProblem} />;
  } else if (alreadyRunning) {
    status = <StatusText>{t.receiveAlreadyRunning}</StatusText>;
  } else if (runningReceives > 0) {
    status = <StatusText>{plural(locale, t.receivingCount, runningReceives)}</StatusText>;
  }

  return (
    <div className="lt-page">
      <Toolbar title={t.transferTitle} scrolled={scrolled} align="center">
        <Segmented
          kind="tabs"
          controls={PANEL_ID}
          label={t.transferTitle}
          value={tab}
          onChange={session.setTab}
          options={[
            { value: "send", label: t.tabSend },
            { value: "receive", label: t.tabReceive },
          ]}
        />
      </Toolbar>

      <div className="lt-scroll" onScroll={(e) => setScrolled(e.currentTarget.scrollTop > 0)}>
        <div
          id={PANEL_ID}
          role="tabpanel"
          aria-labelledby={tabId(PANEL_ID, tab)}
          className="lt-column"
        >
          {tab === "send" ? (
            <SendTab
              t={t}
              locale={locale}
              session={session}
              devices={devices}
              presence={presence}
              contacts={contacts}
              contactPresence={contactPresence}
              outgoing={outgoing}
              transfers={transfers}
              requests={requests}
              onShowPeer={onShowPeer}
              onInvitePerson={onInvitePerson}
              dropHover={dropHover}
              cloudConfigured={cloudConfigured}
              onPick={pick}
              onDismissCreated={dismissCreated}
              onAddDevice={onAddDevice}
              onCloudSetup={onCloudSetup}
            />
          ) : (
            <ReceiveTab
              t={t}
              locale={locale}
              session={session}
              downloadDir={downloadDir}
              platform={platform}
              transfers={transfers}
              onAddDeviceCode={onAddDeviceCode}
            />
          )}
        </div>
      </div>

      <footer className="lt-bottombar">
        <div className="lt-column">
          {/* Always present, so the default button keeps its place at the trailing edge. */}
          {status ?? <StatusText />}
          {tab === "send" ? (
            <PushButton
              variant="primary"
              size="lg"
              title={shortcut("Enter")}
              disabled={!canCreate}
              onClick={session.createLink}
            >
              {session.creating ? t.creatingShare : t.createLink}
              <span className="lt-kbd" aria-hidden>
                {shortcut("Enter")}
              </span>
            </PushButton>
          ) : (
            <PushButton
              id={RECEIVE_SUBMIT_ID}
              variant="primary"
              size="lg"
              title={shortcut("Enter")}
              disabled={!canReceive}
              onClick={session.receive}
            >
              {t.receiveBtn}
              <span className="lt-kbd" aria-hidden>
                {shortcut("Enter")}
              </span>
            </PushButton>
          )}
        </div>
      </footer>
    </div>
  );
}

import { useEffect, useRef, useState } from "react";
import { CheckCircle2, FolderSearch, Loader2, X, XCircle } from "lucide-react";
import { ErrorText } from "@/components/ErrorText";
import { fileGoneError, toProblem, type Problem } from "@/lib/errors";
import { Field, Group, IconButton, PushButton, Row, Section, StatusText } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { useAction } from "@/lib/hooks";
import { fmt, plural, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { extractPairingCode, extractShareLink, inspectTicket, type TicketPreview } from "@/lib/links";
import { fileIcon, revealLabel } from "@/lib/present";
import { receivedTransferId } from "@/lib/sync";
import { api, isTauri, type LinkDescription, type TransferProgressEvent } from "@/lib/tauri";
import { formatBytes, isImeEnter, shortcut } from "@/lib/utils";
import type { ReceiveJob, TransferSession } from "@/state/transfer";

const PASSWORD_ID = "receive-password";
/** The page's default button, which takes focus when a pasted link needs nothing else. */
export const RECEIVE_SUBMIT_ID = "receive-submit";

/** What the form knows about the text in the link field. */
export function readTicketField(text: string) {
  const link = extractShareLink(text);
  const preview = link ? inspectTicket(link) : null;
  return {
    link,
    preview,
    /** An invite (or an old device code) in the share-link field: the other kind of `lightning://` text. */
    deviceCode: link ? null : extractPairingCode(text),
    // Asked for when the link says it needs one, and offered when the link cannot be read.
    passwordRequired: preview?.requiresPassword === true,
    passwordShown: link !== null && (preview === null || preview.requiresPassword),
  };
}

/** How long the link has to stay unchanged before the sender is asked about it. */
const DESCRIBE_DELAY_MS = 400;

type Described = { link: string } & ({ ok: LinkDescription } | { problem: Problem });

/**
 * Ask the sender what `link` is (`describe_link`): who sends it, its name and size. Nothing is
 * downloaded or counted. An answer for an older link is dropped.
 */
function useLinkDescription(link: string | null): Described | null {
  const [described, setDescribed] = useState<Described | null>(null);
  useEffect(() => {
    if (!link || !isTauri()) return;
    let current = true;
    const timer = window.setTimeout(() => {
      api.describeLink(link).then(
        (ok) => current && setDescribed({ link, ok }),
        (error: unknown) => current && setDescribed({ link, problem: toProblem(error) }),
      );
    }, DESCRIBE_DELAY_MS);
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [link]);
  return described && described.link === link ? described : null;
}

function previewLine(t: Dictionary, preview: TicketPreview): string {
  const parts =
    preview.kind === "p2p"
      ? [t.methodDirect, preview.requiresPassword ? t.limitsSummaryPassword : null]
      : [
          t.methodOpenList,
          preview.totalBytes ? formatBytes(preview.totalBytes) : null,
          preview.kind === "open_list_e2ee" ? t.factEncrypted : null,
        ];
  return parts.filter(Boolean).join(" · ");
}

/**
 * Receiving a share link: paste it, see what it is, start. The download itself runs in the
 * background (its progress is in Activity), so the form is free for the next link at once and
 * the results of this session's receives stay listed below it.
 */
export function ReceiveTab({
  t,
  locale,
  session,
  downloadDir,
  platform,
  transfers,
  onAddDeviceCode,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  session: TransferSession;
  downloadDir: string;
  platform: string;
  /** Activity's records, where a finished receive's file is looked up to reveal or open it. */
  transfers: readonly TransferProgressEvent[];
  onAddDeviceCode: (code: string) => void;
}) {
  const field = readTicketField(session.ticket);
  const described = useLinkDescription(field.link);
  const describedOk = described && "ok" in described ? described.ok : null;
  // The sender knows better than the link whether a password is needed.
  const passwordRequired = field.passwordRequired || describedOk?.requires_password === true;
  const passwordShown = field.passwordShown || passwordRequired;
  const onEnter = (e: React.KeyboardEvent) => {
    if (e.key === "Enter" && !isImeEnter(e)) session.receive();
  };

  const linkField = useRef<HTMLInputElement>(null);
  /** Focus what the user has to do next: type the password, or just confirm. */
  const focusNextStep = (fallback: HTMLElement | null) =>
    (document.getElementById(PASSWORD_ID) ?? fallback)?.focus();
  // A link that arrived from outside the form (pasted on some page) is already in the field.
  const { linkOffered, linkOfferHandled } = session;
  useEffect(() => {
    if (!linkOffered) return;
    focusNextStep(document.getElementById(RECEIVE_SUBMIT_ID));
    linkOfferHandled();
  }, [linkOffered, linkOfferHandled]);

  return (
    <>
      <Section
        note={
          <>
            {fmt(t.receiveSavedTo, { dir: downloadDir })}
            <br />
            {fmt(t.receivePasteHint, { k: shortcut("V") })}
          </>
        }
      >
        <Group>
          <Row
            label={t.receiveLink}
            description={
              field.deviceCode && (
                <StatusText>
                  {t.receiveIsDeviceCode}{" "}
                  <button
                    type="button"
                    className="lt-link lt-link-inline"
                    onClick={() => onAddDeviceCode(field.deviceCode!)}
                  >
                    {t.receiveAddDeviceAction}
                  </button>
                </StatusText>
              )
            }
          >
            {/* Not focused on its own: arrowing through the tabs must leave focus on the tabs,
                and a pasted link reaches the field from anywhere. */}
            <Field
              ref={linkField}
              width="xl"
              aria-label={t.receiveLink}
              placeholder={t.receiveLinkPlaceholder}
              value={session.ticket}
              onChange={(e) => session.setTicket(e.target.value)}
              onKeyDown={onEnter}
            />
          </Row>
          {field.preview && (
            <TicketRow
              t={t}
              locale={locale}
              preview={field.preview}
              described={describedOk}
            />
          )}
          {described && "problem" in described && (
            <Row label={t.receiveDescribeFailed}>
              <ErrorText t={t} problem={described.problem} />
            </Row>
          )}
          {passwordShown && (
            <Row label={t.limitPassword}>
              <Field
                id={PASSWORD_ID}
                type="password"
                width="md"
                aria-label={t.limitPassword}
                aria-required={passwordRequired || undefined}
                autoComplete="off"
                placeholder={
                  passwordRequired ? t.receivePasswordRequired : t.receivePasswordPlaceholder
                }
                value={session.ticketPassword}
                onChange={(e) => session.setTicketPassword(e.target.value)}
                onKeyDown={onEnter}
              />
            </Row>
          )}
        </Group>
      </Section>

      {session.receives.length > 0 && (
        <Section title={t.receiveRecent}>
          <Group>
            {session.receives.map((job) => (
              <ReceiveRow
                key={job.id}
                t={t}
                locale={locale}
                job={job}
                taskId={job.state === "done" ? receivedTransferId(transfers, job.files) : null}
                platform={platform}
                onDismiss={() => session.dismissReceive(job.id)}
                onRetry={() => {
                  session.retryReceive(job);
                  // After the form has rendered with the link (and its password row).
                  requestAnimationFrame(() => focusNextStep(linkField.current));
                }}
              />
            ))}
          </Group>
        </Section>
      )}
    </>
  );
}

/** What the pasted link is, before anything is downloaded; the sender's answer when it came. */
function TicketRow({
  t,
  locale,
  preview,
  described,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  preview: TicketPreview;
  described: LinkDescription | null;
}) {
  const name = described?.name || preview.name;
  const Icon = fileIcon(name, preview.folder);
  const size = described?.total_bytes ?? null;
  const count = described?.file_count ?? null;
  const facts = described
    ? [
        described.own
          ? t.receiveOwnShare
          : described.sender
            ? fmt(t.receiveFromSender, { name: described.sender.name })
            : null,
        previewLine(t, { ...preview, requiresPassword: described.requires_password }),
        // An OpenList link carries its size, and `previewLine` already shows it.
        size !== null && preview.totalBytes === null ? formatBytes(size) : null,
        count !== null && count > 1 ? plural(locale, t.receiveFileCount, count) : null,
      ]
        .filter(Boolean)
        .join(" · ")
    : previewLine(t, preview);
  return (
    <Row
      leading={<Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} aria-hidden />}
      label={name || t.receiveUnnamed}
      title={name || undefined}
      description={facts}
    />
  );
}

function ReceiveRow({
  t,
  locale,
  job,
  taskId,
  platform,
  onDismiss,
  onRetry,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  job: ReceiveJob;
  /** The Activity record of this receive once it is done, if it names a file here. */
  taskId: string | null;
  platform: string;
  onDismiss: () => void;
  onRetry: () => void;
}) {
  const reveal = useAction(async (id: string) => {
    await api.revealTransfer(id).catch((error) => Promise.reject(fileGoneError(error)));
  });
  const open = useAction(async (id: string) => {
    const outcome = await api
      .openTransfer(id)
      .catch((error) => Promise.reject(fileGoneError(error)));
    if (outcome === "revealed") announce(t.openRevealedInstead);
  });
  const problem = reveal.problem ?? open.problem;
  const name = job.preview?.name || t.receiveUnnamed;
  const fileId = isTauri() ? taskId : null;

  return (
    <Row
      leading={
        job.state === "running" ? (
          <Loader2 className="lt-spin lt-secondary h-4 w-4 shrink-0" aria-hidden />
        ) : job.state === "done" ? (
          <CheckCircle2 className="lt-ok-text h-4 w-4 shrink-0" aria-hidden />
        ) : (
          <XCircle className="lt-danger-text h-4 w-4 shrink-0" aria-hidden />
        )
      }
      label={
        fileId ? (
          <button
            type="button"
            className="lt-row-open"
            title={fmt(t.openFile, { name })}
            disabled={open.pending}
            onClick={() => {
              reveal.clearProblem();
              void open.run(fileId);
            }}
          >
            {name}
          </button>
        ) : (
          name
        )
      }
      title={fileId ? undefined : name}
      onDoubleClick={fileId ? () => void open.run(fileId) : undefined}
      description={
        <>
          {job.state === "running" && <StatusText>{t.receiveRunning}</StatusText>}
          {job.state === "done" && (
            <StatusText tone="ok">{plural(locale, t.receiveDone, job.files.length)}</StatusText>
          )}
          {job.state === "failed" && job.problem && <ErrorText t={t} problem={job.problem} />}
          {problem && <ErrorText t={t} problem={problem} className="lt-row-status" />}
        </>
      }
    >
      {fileId && (
        <IconButton
          aria-label={revealLabel(t, platform)}
          title={revealLabel(t, platform)}
          disabled={reveal.pending}
          onClick={() => {
            open.clearProblem();
            void reveal.run(fileId);
          }}
        >
          <FolderSearch className="h-3.5 w-3.5" />
        </IconButton>
      )}
      {job.state === "failed" && <PushButton onClick={onRetry}>{t.tryAgain}</PushButton>}
      {job.state !== "running" && (
        <IconButton
          aria-label={fmt(t.dismissNamed, { name })}
          title={t.close}
          onClick={onDismiss}
        >
          <X className="h-3.5 w-3.5" />
        </IconButton>
      )}
    </Row>
  );
}

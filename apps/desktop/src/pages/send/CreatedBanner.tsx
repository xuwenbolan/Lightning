import { useEffect, useRef } from "react";
import { Check, X } from "lucide-react";
import { Group, IconButton, PushButton, Row, Section, StatusText } from "@/components/ui/primitives";
import { announce } from "@/lib/announce";
import { useCopy } from "@/lib/hooks";
import type { Dictionary, SupportedLocale } from "@/lib/i18n";
import { formatBytes, keyLabel } from "@/lib/utils";
import type { CreatedShare } from "@/state/transfer";
import { ShareFacts } from "./ShareFacts";

/** "Your link is ready": the link, a way to copy it again, and what it allows. Esc dismisses. */
export function CreatedBanner({
  t,
  locale,
  created,
  onCopied,
  onDismiss,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  created: CreatedShare;
  onCopied: () => void;
  onDismiss: () => void;
}) {
  const { share } = created;
  const { state, copy } = useCopy(
    { copied: t.copied, failed: t.copyFailed },
    { kind: "own_share_link" },
  );
  // Creating the link disabled the button that had focus (nothing is selected any more). Put
  // focus on the next thing the user may want: copying the link again.
  const copyButton = useRef<HTMLButtonElement>(null);
  const headline = created.copied ? t.shareReadyCopied : t.shareReady;
  const spoken = useRef("");
  useEffect(() => {
    copyButton.current?.focus({ preventScroll: true });
    copyButton.current?.scrollIntoView({ block: "nearest" });
  }, [share.id]);
  // Said once per share: the banner appears away from where the user was looking.
  useEffect(() => {
    if (spoken.current === share.id) return;
    spoken.current = share.id;
    announce(headline);
  }, [share.id, headline]);

  return (
    <Section>
      <div className="lt-appear">
        <Group>
          <Row
            leading={
              <span className="lt-ok-badge" aria-hidden>
                <Check className="h-3 w-3" strokeWidth={3} />
              </span>
            }
            label={created.copied ? t.shareReadyCopied : t.shareReady}
            description={`${share.name} · ${formatBytes(share.total_bytes)}`}
          >
            <IconButton
              aria-label={t.close}
              title={`${t.close} (${keyLabel("Escape")})`}
              onClick={onDismiss}
            >
              <X className="h-3.5 w-3.5" />
            </IconButton>
          </Row>
          <div className="lt-row lt-row-stack">
            <div className="lt-link-field">
              <span className="lt-mono lt-secondary lt-truncate lt-selectable flex-1">
                {share.share_uri}
              </span>
              <PushButton
                ref={copyButton}
                onClick={async () => {
                  if (await copy(share.share_uri)) onCopied();
                }}
              >
                {state === "copied" ? t.copied : t.copyLink}
              </PushButton>
            </div>
            {/* The clipboard can refuse (another app has it, the window lost focus during a
                long upload). The link is above and selectable; say so instead of pretending. */}
            {(state === "failed" || (!created.copied && state === "idle")) && (
              <StatusText tone="danger" live={state === "failed"}>
                {t.copyFailed}
              </StatusText>
            )}
            <ShareFacts share={share} t={t} locale={locale} />
          </div>
        </Group>
      </div>
    </Section>
  );
}

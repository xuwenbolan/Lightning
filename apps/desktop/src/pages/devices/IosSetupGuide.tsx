import { useState } from "react";
import { Check, Loader2 } from "lucide-react";
import { CopyButton } from "@/components/CopyButton";
import { ErrorText } from "@/components/ErrorText";
import {
  Group,
  PushButton,
  Row,
  Section,
  Select,
  StatusText,
} from "@/components/ui/primitives";
import { useAction, useExpired } from "@/lib/hooks";
import { fmt, type Dictionary, type SupportedLocale } from "@/lib/i18n";
import { svgDataUrl } from "@/lib/qr";
import { api, type IosShortcutKind } from "@/lib/tauri";
import type { CoreData } from "@/state/core-data";
import { openPageCode, type IosSetupView } from "../people/view";

const SHORTCUT_ORDER: IosShortcutKind[] = ["send_clipboard", "pull_clipboard", "send_files"];

function shortcutText(t: Dictionary, kind: IosShortcutKind): { name: string; desc: string } {
  switch (kind) {
    case "send_clipboard":
      return { name: t.iosShortcutSendClipboard, desc: t.iosShortcutSendClipboardDesc };
    case "pull_clipboard":
      return { name: t.iosShortcutPullClipboard, desc: t.iosShortcutPullClipboardDesc };
    case "send_files":
      return { name: t.iosShortcutSendFiles, desc: t.iosShortcutSendFilesDesc };
  }
}

/**
 * "Add iOS Shortcuts": install the profile (the bridge's root certificate and a Home Screen
 * icon), trust the root, check the connection, add the pre-made Shortcuts, then hand them
 * their credentials as a QR code. Everything goes from the desktop to the phone by QR code;
 * nothing is moved by hand. The core keeps the LAN service listening while the guide is open.
 * Shown in the device invite sheet (Phone › iPhone), whose title and footer frame it.
 */
export function IosSetupGuide({
  t,
  locale,
  ios,
  data,
  onChange,
}: {
  t: Dictionary;
  locale: SupportedLocale;
  ios: IosSetupView;
  data: Pick<CoreData, "deviceChanged">;
  onChange: (patch: Partial<IosSetupView>) => void;
}) {
  const { setup, credentials } = ios;
  const [linkIndex, setLinkIndex] = useState(0);
  const expired = useExpired(setup.links_expire_at);
  const time = (iso: string) =>
    new Date(iso).toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });

  const renew = useAction(async () => {
    // A new guide replaces this one in the core, with new one-time links.
    onChange({ setup: await api.startIosSetup() });
    setLinkIndex(0);
  });
  const pairPage = useAction(async () => {
    const name = fmt(t.iosPageDeviceName, { name: ios.name.trim() || "iPhone" });
    const code = await api.startPhonePairing(name, "ios");
    onChange({ page: { code, expired: false, paired: null } });
  });
  const createCode = useAction(async () => {
    const made = await api.createShortcutCredentials(ios.name);
    data.deviceChanged(made.device);
    onChange({ credentials: made });
  });

  const link = setup.profile_links[linkIndex] ?? setup.profile_links[0];
  const short = setup.ca_fingerprint_short;
  const offered = new Map(setup.shortcuts.map((s) => [s.kind, s]));
  const missing = SHORTCUT_ORDER.filter((kind) => !offered.has(kind));
  const fromDesktop = setup.shortcuts.some((s) => s.source === "desktop");
  const problem = renew.problem;
  const page = ios.page;
  // The link to the origin the icon opens; the code's other links are IP addresses.
  const pageLink = page
    ? (page.code.pair_links.find((l) => setup.web_clip_url.startsWith(`${l.address}/`)) ??
      page.code.pair_links[0])
    : undefined;

  return (
    <>
      <Section
        title={t.iosStep1Title}
        note={problem ? <ErrorText t={t} problem={problem} /> : t.iosStep1Note}
      >
        <Group>
          {link && !expired && (
            <div className="lt-qr-wrap">
              <img className="lt-qr" src={svgDataUrl(link.qr_svg)} alt={t.iosStep1Title} />
            </div>
          )}
          {link && !expired && (
            <Row label={t.pairOtherAddress}>
              {setup.profile_links.length > 1 ? (
                <Select
                  aria-label={t.pairOtherAddress}
                  value={String(linkIndex)}
                  onChange={(e) => setLinkIndex(Number(e.target.value))}
                >
                  {setup.profile_links.map((l, i) => (
                    <option key={l.url} value={i}>
                      {l.address}
                    </option>
                  ))}
                </Select>
              ) : (
                <span className="lt-value">{link.address}</span>
              )}
            </Row>
          )}
          <Row
            label={t.iosCaFingerprint}
            description={fmt(t.iosCaFingerprintDesc, { short })}
            indent
          >
            <span className="lt-value" title={setup.ca_fingerprint}>
              {setup.ca_fingerprint}
            </span>
          </Row>
          <Row
            label={
              expired
                ? t.iosLinksExpired
                : fmt(t.iosLinksValidUntil, { time: time(setup.links_expire_at) })
            }
          >
            <PushButton
              variant={expired ? "primary" : "default"}
              disabled={renew.pending}
              onClick={() => renew.run()}
            >
              {t.iosNewLinks}
            </PushButton>
          </Row>
        </Group>
      </Section>

      <Section
        title={t.iosStep2Title}
        note={fmt(t.iosStep2Note, { host: setup.local_host_hint })}
      >
        <Group className="lt-steps">
          <Row leading={<span className="lt-step-num">1</span>} label={fmt(t.iosStep2Install, { short })} />
          <Row leading={<span className="lt-step-num">2</span>} label={t.iosStep2Verify} />
          <Row leading={<span className="lt-step-num">3</span>} label={t.iosStep2Trust} />
        </Group>
      </Section>

      <Section
        title={t.iosStep3Title}
        note={pairPage.problem ? <ErrorText t={t} problem={pairPage.problem} /> : t.iosStep3Desc}
      >
        <Group>
          <Row label={t.iosWebClipAddress}>
            <span className="lt-value">{setup.web_clip_url}</span>
          </Row>
          {page?.paired ? (
            <Row
              leading={<Check className="lt-ok-text h-4 w-4 shrink-0" aria-hidden />}
              label={<StatusText tone="ok">{t.iosPagePaired}</StatusText>}
              description={fmt(t.iosPagePairedNote, { name: page.paired })}
            />
          ) : page && pageLink && !page.expired ? (
            <>
              <div className="lt-qr-wrap">
                <img className="lt-qr" src={svgDataUrl(pageLink.qr_svg)} alt={t.iosPagePair} />
              </div>
              <Row
                leading={<Loader2 className="lt-spin lt-secondary h-4 w-4 shrink-0" aria-hidden />}
                label={t.iosPageScan}
                description={fmt(t.pairExpiresAt, { time: time(page.code.expires_at) })}
              />
            </>
          ) : (
            <Row
              label={page?.expired ? t.pairExpired : t.iosPageUnpaired}
              description={t.iosPageUnpairedDesc}
            >
              <PushButton disabled={pairPage.pending} onClick={() => pairPage.run()}>
                {page?.expired ? t.pairNewCode : t.iosPagePair}
              </PushButton>
            </Row>
          )}
        </Group>
      </Section>

      {(setup.shortcuts.length > 0 || missing.length > 0) && (
        <Section
          title={t.iosStep4Title}
          note={
            <>
              {setup.shortcuts.length > 0 && t.iosStep4Note}{" "}
              {fromDesktop && t.iosStep4NoteDesktop}{" "}
              {missing.length > 0 &&
                fmt(t.iosShortcutsMissing, {
                  names: missing.map((kind) => shortcutText(t, kind).name).join(locale === "zh-CN" ? "」「" : "”, “"),
                })}
            </>
          }
        >
          {setup.shortcuts.length > 0 && (
            <Group>
              <div className="lt-qr-grid">
                {SHORTCUT_ORDER.flatMap((kind) => {
                  const offer = offered.get(kind);
                  if (!offer || (offer.source === "desktop" && expired)) return [];
                  const text = shortcutText(t, kind);
                  return [
                    <div key={kind} className="lt-qr-tile">
                      <img className="lt-qr" src={svgDataUrl(offer.qr_svg)} alt={text.name} />
                      <div>{text.name}</div>
                      <div className="lt-qr-caption">{text.desc}</div>
                    </div>,
                  ];
                })}
              </div>
            </Group>
          )}
        </Section>
      )}

      <Section
        title={t.iosStep5Title}
        note={
          createCode.problem ? (
            <ErrorText t={t} problem={createCode.problem} />
          ) : credentials ? (
            t.iosStep5Secret
          ) : (
            t.iosStep5Desc
          )
        }
      >
        <Group>
          {credentials ? (
            <>
              {!ios.connected && (
                <div className="lt-qr-wrap">
                  <img
                    className="lt-qr"
                    src={svgDataUrl(credentials.setup_qr_svg)}
                    alt={t.iosStep5Title}
                  />
                </div>
              )}
              <Row label={t.iosSetupCode} indent>
                <span className="lt-value">{credentials.setup_code}</span>
                <CopyButton
                  t={t}
                  value={credentials.setup_code}
                  label={fmt(t.copyNamed, { name: t.iosSetupCode })}
                />
              </Row>
              {ios.connected ? (
                <Row
                  leading={<Check className="lt-ok-text h-4 w-4 shrink-0" aria-hidden />}
                  label={<StatusText tone="ok">{t.iosConnected}</StatusText>}
                  description={fmt(t.iosConnectedNote, { name: credentials.device.name })}
                />
              ) : (
                <Row
                  leading={<Loader2 className="lt-spin lt-secondary h-4 w-4 shrink-0" aria-hidden />}
                  label={t.iosWaiting}
                />
              )}
            </>
          ) : (
            <Row label={t.iosStep5Title} description={t.iosStep5Desc}>
              <PushButton
                variant="primary"
                disabled={createCode.pending}
                onClick={() => createCode.run()}
              >
                {t.iosStep5Create}
              </PushButton>
            </Row>
          )}
        </Group>
      </Section>

    </>
  );
}

/** Close the guide in the core: its download links and an unused Home Screen page code stop
 *  working. */
export async function closeIosSetup(ios: IosSetupView): Promise<void> {
  const page = openPageCode(ios);
  if (page) await api.cancelPhonePairing(page).catch(() => {});
  await api.cancelIosSetup(ios.setup.setup_id).catch(() => {});
}

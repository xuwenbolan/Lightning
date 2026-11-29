import { useEffect, useState } from "react";
import { Check, Loader2, Send } from "lucide-react";
import {
  EmptyState,
  Group,
  PushButton,
  Row,
  Section,
  SectionHead,
  Segmented,
  StatusDot,
} from "@/components/ui/primitives";
import {
  api,
  type DevicePresence,
  type ShareMode,
  type ShareRecord,
  type TrustedDevice,
} from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";
import { canPushTo, deviceStatus, fileIcon, isPhone, platformIcon } from "@/lib/present";
import { shortcut } from "@/lib/utils";

/** Explorer / Finder "Send with Lightning": the paths arrive by event; pick a device or make a link. */
export function QuickSend({
  locale,
  devices,
  presence,
}: {
  locale: SupportedLocale;
  devices: TrustedDevice[];
  presence: Record<string, DevicePresence>;
}) {
  const t = dictionaries[locale];
  const [paths, setPaths] = useState<string[]>([]);
  const [mode, setMode] = useState<ShareMode>("p2p_seeding");
  const [created, setCreated] = useState<ShareRecord | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [sentTo, setSentTo] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    api
      .onQuickSendPaths((incoming) => {
        setPaths(incoming);
        setCreated(null);
        setSentTo(null);
        setError(null);
      })
      .then((fn) => {
        unlisten = fn;
      });
    return () => unlisten?.();
  }, []);

  async function createLink() {
    if (paths.length === 0 || busy) return;
    setBusy("link");
    setError(null);
    try {
      const share = await api.createShare({
        paths,
        mode,
        encryption: mode === "open_list_archive" ? "e2ee" : undefined,
        burn_after_read: false,
      });
      setCreated(share);
      await navigator.clipboard.writeText(share.share_uri);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  }

  async function sendTo(device: TrustedDevice) {
    if (paths.length === 0 || busy) return;
    setBusy(device.id);
    setError(null);
    try {
      if (isPhone(device)) {
        await api.queueForPhone(device.id, paths);
      } else {
        await api.sendToDevice(device.id, paths);
      }
      setSentTo(device.name);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  }

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) createLink();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const targets = devices.filter((d) => canPushTo(d) || isPhone(d));

  return (
    <div className="lt-app lt-popup" style={{ padding: "16px 16px 0" }} data-tauri-drag-region>
      {paths.length === 0 ? (
        <EmptyState icon={Send} title={t.quickSendTitle} description={t.quickSendEmpty} />
      ) : (
        <>
          <Section>
            <Group>
              <div className="lt-filelist" style={{ maxHeight: 112 }}>
                {paths.map((p) => {
                  const Icon = fileIcon(p);
                  return (
                    <Row
                      key={p}
                      leading={<Icon className="lt-secondary h-4 w-4 shrink-0" strokeWidth={1.5} />}
                      label={p.split(/[\\/]/).pop()}
                    />
                  );
                })}
              </div>
            </Group>
          </Section>

          {targets.length > 0 && (
            <Section>
              <SectionHead title={t.myDevices} />
              <div className="lt-tiles">
                {targets.map((device) => {
                  const Icon = platformIcon(device.platform);
                  const st = deviceStatus(t, locale, device, presence[device.id]);
                  const phone = isPhone(device);
                  const ready = phone || !!presence[device.id]?.online;
                  return (
                    <button
                      key={device.id}
                      type="button"
                      className="lt-tile"
                      data-armed={ready}
                      disabled={!ready || !!busy}
                      title={
                        phone ? t.devicePhoneQueueHint.replace("{name}", device.name) : undefined
                      }
                      onClick={() => sendTo(device)}
                    >
                      <Icon />
                      <span className="lt-tile-name lt-truncate">{device.name}</span>
                      <span className="lt-tile-status">
                        {busy === device.id ? (
                          <>
                            <Loader2 className="lt-spin" />
                            {t.deviceSending}
                          </>
                        ) : sentTo === device.name ? (
                          <span
                            style={{ color: "var(--ok)" }}
                            className="inline-flex items-center gap-1"
                          >
                            <Check strokeWidth={2.5} />
                            {phone ? t.deviceQueued : t.deviceSent}
                          </span>
                        ) : (
                          <>
                            <StatusDot tone={st.tone} />
                            <span className="lt-truncate">{st.text}</span>
                          </>
                        )}
                      </span>
                    </button>
                  );
                })}
              </div>
            </Section>
          )}

          <Section>
            <SectionHead title={t.linkTitle} />
            <Segmented
              value={mode === "open_list_archive" ? "open_list_archive" : "p2p_seeding"}
              onChange={(v) => setMode(v as ShareMode)}
              options={[
                { value: "p2p_seeding", label: t.methodDirect },
                { value: "open_list_archive", label: t.methodOpenList },
              ]}
            />
          </Section>
        </>
      )}

      <footer className="lt-actionbar" style={{ margin: "auto -16px 0", padding: "10px 16px" }}>
        <span
          className="lt-truncate"
          style={{ color: error ? "var(--danger)" : created ? "var(--ok)" : undefined }}
        >
          {error ??
            (created ? t.quickCopied : sentTo ? t.deviceSentTo.replace("{name}", sentTo) : "")}
        </span>
        <PushButton
          variant="primary"
          disabled={paths.length === 0 || !!busy}
          onClick={createLink}
          title={shortcut("Enter")}
        >
          {busy === "link" ? t.creatingShare : t.quickCreateBtn}
        </PushButton>
      </footer>
    </div>
  );
}

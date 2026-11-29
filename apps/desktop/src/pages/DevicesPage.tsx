import { useState } from "react";
import { Laptop, Smartphone, Trash2, Copy, Shield } from "lucide-react";
import { Badge, Button, Card, Input } from "@/components/ui/primitives";
import { api, type PairingInfo, type TrustedDevice } from "@/lib/tauri";
import { dictionaries, type Dictionary, type SupportedLocale } from "@/lib/i18n";

function platformLabel(t: Dictionary, platform: TrustedDevice["platform"]): string {
  const map: Record<TrustedDevice["platform"], string> = {
    windows: t.platformWindows,
    mac_os: t.platformMac,
    ios: t.platformIos,
    linux: t.platformLinux,
    unknown: t.platformUnknown,
  };
  return map[platform] ?? t.platformUnknown;
}

export function DevicesPage({
  locale,
  nodeId,
  bridgePort,
  devices,
  onRefresh,
}: {
  locale: SupportedLocale;
  nodeId: string;
  bridgePort: number | null;
  devices: TrustedDevice[];
  onRefresh: () => void;
}) {
  const t = dictionaries[locale];
  const [iosName, setIosName] = useState("iPhone");
  const [pairing, setPairing] = useState<PairingInfo | null>(null);

  async function handlePairIos() {
    const info = await api.pairIosDevice(iosName.trim() || "iPhone");
    setPairing(info);
    onRefresh();
  }

  return (
    <div className="space-y-5">
      <div>
        <h2 className="text-lg font-semibold">{t.devicesTitle}</h2>
        <p className="text-xs text-muted-foreground">{t.devicesSubtitle}</p>
      </div>

      <Card className="space-y-1">
        <div className="flex items-center justify-between text-xs text-muted-foreground">
          <span>{t.deviceIdLabel}</span>
          <Badge variant={bridgePort ? "success" : "secondary"}>
            {bridgePort ? t.bridgeOn.replace("{port}", String(bridgePort)) : t.bridgeOff}
          </Badge>
        </div>
        <code className="block break-all text-xs select-all">{nodeId}</code>
      </Card>

      {/* iOS Shortcuts Pairing */}
      <Card className="space-y-3">
        <div className="flex items-center gap-2 text-sm font-medium">
          <Smartphone className="h-4 w-4 text-primary" /> {t.iosPairingTitle}
        </div>
        <p className="text-xs text-muted-foreground">{t.iosPairingDesc}</p>
        <div className="flex gap-2">
          <Input
            placeholder={t.iosNamePlaceholder}
            value={iosName}
            onChange={(e) => setIosName(e.target.value)}
          />
          <Button onClick={handlePairIos}>{t.pairIosBtn}</Button>
        </div>

        {pairing && (
          <div className="space-y-2 rounded-lg border border-primary/30 bg-primary/5 p-3 text-xs">
            <p className="font-medium">{t.tokenNotice}</p>
            <div className="flex items-center justify-between gap-2 rounded bg-background/80 p-2">
              <div className="min-w-0">
                <span className="text-[10px] text-muted-foreground block">{t.pairAddress}</span>
                <code className="block truncate select-all">
                  {pairing.tls_enabled ? "https" : "http"}://{pairing.local_host_hint}:
                  {pairing.bridge_port}
                </code>
              </div>
              <Button
                size="sm"
                variant="ghost"
                onClick={() =>
                  navigator.clipboard.writeText(
                    `${pairing.tls_enabled ? "https" : "http"}://${pairing.local_host_hint}:${pairing.bridge_port}`
                  )
                }
              >
                <Copy className="h-3.5 w-3.5" />
              </Button>
            </div>
            {pairing.tls_fingerprint && (
              <div className="rounded bg-background/80 p-2">
                <span className="text-[10px] text-muted-foreground block">
                  {t.pairFingerprint}
                </span>
                <code className="block truncate select-all">{pairing.tls_fingerprint}</code>
              </div>
            )}
            <div className="flex items-center justify-between gap-2 rounded bg-background/80 p-2">
              <div className="min-w-0">
                <span className="text-[10px] text-muted-foreground block">
                  {t.pairToken}
                </span>
                <code className="block truncate select-all">{pairing.bearer_token}</code>
              </div>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => navigator.clipboard.writeText(pairing.bearer_token)}
              >
                <Copy className="h-3.5 w-3.5" />
              </Button>
            </div>
            <div className="flex items-center justify-between gap-2 rounded bg-background/80 p-2">
              <div className="min-w-0">
                <span className="text-[10px] text-muted-foreground block">
                  {t.pairDeviceKey}
                </span>
                <code className="block truncate select-all">{pairing.device_key_hex}</code>
              </div>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => navigator.clipboard.writeText(pairing.device_key_hex)}
              >
                <Copy className="h-3.5 w-3.5" />
              </Button>
            </div>
          </div>
        )}
      </Card>

      {/* Trusted Device List */}
      <div className="space-y-2">
        {devices.length === 0 && (
          <Card className="py-8 text-center text-sm text-muted-foreground">{t.devicesEmpty}</Card>
        )}
        {devices.map((dev) => (
          <Card key={dev.id} className="flex items-center justify-between">
            <div className="flex items-center gap-3">
              {dev.platform === "ios" ? (
                <Smartphone className="h-5 w-5 text-primary" />
              ) : (
                <Laptop className="h-5 w-5 text-primary" />
              )}
              <div>
                <div className="flex items-center gap-2">
                  <span className="text-sm font-medium">{dev.name}</span>
                  <Badge variant="success">
                    <Shield className="h-3 w-3" /> {t.trustedBadge}
                  </Badge>
                </div>
                <p className="text-xs text-muted-foreground">{platformLabel(t, dev.platform)}</p>
              </div>
            </div>
            <Button
              size="icon"
              variant="ghost"
              aria-label={t.removeDevice}
              title={t.removeDevice}
              onClick={async () => {
                await api.removeDevice(dev.id);
                onRefresh();
              }}
            >
              <Trash2 className="h-4 w-4 text-destructive" />
            </Button>
          </Card>
        ))}
      </div>
    </div>
  );
}

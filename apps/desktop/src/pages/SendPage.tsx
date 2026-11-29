import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  CloudUpload,
  Copy,
  Download,
  FolderOpen,
  FilePlus2,
  Flame,
  Lock,
  Radio,
  Check,
} from "lucide-react";
import { Badge, Button, Card, Input, Switch } from "@/components/ui/primitives";
import {
  api,
  isTauri,
  type ArchiveEncryption,
  type ShareMode,
  type ShareRecord,
} from "@/lib/tauri";
import { dictionaries, type SupportedLocale } from "@/lib/i18n";
import { formatBytes } from "@/lib/utils";

export function SendPage({
  locale,
  onShareCreated,
}: {
  locale: SupportedLocale;
  onShareCreated: (share: ShareRecord) => void;
}) {
  const t = dictionaries[locale];
  const [paths, setPaths] = useState<string[]>([]);
  const [mode, setMode] = useState<ShareMode>("p2p_seeding");
  const [encryption, setEncryption] = useState<ArchiveEncryption>("e2ee");
  const [password, setPassword] = useState("");
  const [ttlHours, setTtlHours] = useState("24");
  const [maxDownloads, setMaxDownloads] = useState("");
  const [burnAfterRead, setBurnAfterRead] = useState(false);
  const [creating, setCreating] = useState(false);
  const [createdShare, setCreatedShare] = useState<ShareRecord | null>(null);
  const [copied, setCopied] = useState(false);

  const [recvTicket, setRecvTicket] = useState("");
  const [recvPassword, setRecvPassword] = useState("");
  const [statusMsg, setStatusMsg] = useState<string | null>(null);

  async function pickFiles(directory: boolean) {
    if (!isTauri()) return;
    const selected = await open({ multiple: !directory, directory });
    if (!selected) return;
    const list = Array.isArray(selected) ? selected : [selected];
    setPaths((prev) => Array.from(new Set([...prev, ...list])));
  }

  async function handleCreate() {
    if (paths.length === 0) return;
    setCreating(true);
    setStatusMsg(null);
    try {
      const share = await api.createShare({
        paths,
        mode,
        encryption: mode === "open_list_archive" ? encryption : undefined,
        password: password.trim() || undefined,
        ttl_hours: ttlHours ? Number(ttlHours) : undefined,
        max_downloads: maxDownloads ? Number(maxDownloads) : undefined,
        burn_after_read: burnAfterRead,
      });
      setCreatedShare(share);
      onShareCreated(share);
      setPaths([]);
    } catch (e) {
      setStatusMsg(String(e));
    } finally {
      setCreating(false);
    }
  }

  async function handleReceive() {
    if (!recvTicket.trim()) return;
    setStatusMsg(null);
    try {
      const files = await api.receiveTicket(recvTicket.trim(), recvPassword.trim() || undefined);
      setStatusMsg(`✅ Received ${files.length} file(s)`);
      setRecvTicket("");
      setRecvPassword("");
    } catch (e) {
      setStatusMsg(`❌ ${String(e)}`);
    }
  }

  return (
    <div className="space-y-5">
      <div>
        <h2 className="text-lg font-semibold">{t.sendTitle}</h2>
        <p className="text-xs text-muted-foreground">{t.sendSubtitle}</p>
      </div>

      {/* Drop / Picker zone */}
      <Card className="border-dashed border-2 border-primary/35 p-6 text-center space-y-3">
        <p className="text-sm text-muted-foreground">{t.dropHint}</p>
        <div className="flex justify-center gap-2">
          <Button variant="secondary" onClick={() => pickFiles(false)}>
            <FilePlus2 className="h-4 w-4" /> {t.pickFiles}
          </Button>
          <Button variant="outline" onClick={() => pickFiles(true)}>
            <FolderOpen className="h-4 w-4" /> {t.pickFolder}
          </Button>
        </div>
        {paths.length > 0 && (
          <div className="mt-3 flex flex-wrap justify-center gap-1.5">
            {paths.map((p) => (
              <Badge key={p} variant="default" className="max-w-xs truncate">
                {p.split(/[\\/]/).pop()}
              </Badge>
            ))}
          </div>
        )}
      </Card>

      {/* Dual Delivery Mode Selector */}
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
        <Card
          onClick={() => setMode("p2p_seeding")}
          className={`cursor-pointer transition-all ${
            mode !== "open_list_archive" ? "ring-2 ring-primary" : "opacity-80 hover:opacity-100"
          }`}
        >
          <div className="flex items-center gap-2 font-medium text-sm">
            <Radio className="h-4 w-4 text-primary" /> {t.modeP2pSeeding}
          </div>
          <p className="mt-1 text-xs text-muted-foreground">{t.modeP2pDesc}</p>
        </Card>

        <Card
          onClick={() => setMode("open_list_archive")}
          className={`cursor-pointer transition-all ${
            mode === "open_list_archive" ? "ring-2 ring-primary" : "opacity-80 hover:opacity-100"
          }`}
        >
          <div className="flex items-center gap-2 font-medium text-sm">
            <CloudUpload className="h-4 w-4 text-primary" /> {t.modeOpenList}
          </div>
          <p className="mt-1 text-xs text-muted-foreground">{t.modeOpenListDesc}</p>
        </Card>
      </div>

      {/* Zipline-inspired Policy & Archive Encryption */}
      <Card className="space-y-3">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 text-sm font-medium">
            <Lock className="h-4 w-4 text-primary" /> {t.policyTitle}
          </div>
          <Badge variant={mode === "open_list_archive" ? "warning" : "success"}>
            {mode === "open_list_archive" ? "OpenList Native" : "Lightning Enforced"}
          </Badge>
        </div>
        <p className="text-xs leading-relaxed text-muted-foreground">
          {mode === "open_list_archive" ? t.policyScopeOpenList : t.policyScopeP2p}
        </p>

        {mode === "open_list_archive" && (
          <div className="flex gap-2">
            <Button
              size="sm"
              variant={encryption === "e2ee" ? "default" : "outline"}
              onClick={() => setEncryption("e2ee")}
            >
              {t.archiveE2ee}
            </Button>
            <Button
              size="sm"
              variant={encryption === "plain_direct" ? "default" : "outline"}
              onClick={() => setEncryption("plain_direct")}
            >
              {t.archivePlain}
            </Button>
          </div>
        )}

        <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
          {mode !== "open_list_archive" && (
            <Input
              type="password"
              placeholder={t.policyPassword}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          )}
          <Input
            type="number"
            placeholder={t.policyTtl}
            value={ttlHours}
            onChange={(e) => setTtlHours(e.target.value)}
          />
          {mode !== "open_list_archive" && (
            <Input
              type="number"
              placeholder={t.policyMaxDownloads}
              value={maxDownloads}
              disabled={burnAfterRead}
              onChange={(e) => setMaxDownloads(e.target.value)}
            />
          )}
        </div>

        {mode !== "open_list_archive" && (
          <div className="flex items-center justify-between pt-1">
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              <Flame className="h-4 w-4 text-amber-500" />
              {t.policyBurn}
            </div>
            <Switch checked={burnAfterRead} onCheckedChange={setBurnAfterRead} />
          </div>
        )}

        <Button
          className="w-full"
          disabled={paths.length === 0 || creating}
          onClick={handleCreate}
        >
          {t.createShareBtn}
        </Button>
      </Card>

      {createdShare && (
        <Card className="border-emerald-500/40 bg-emerald-500/5 space-y-2">
          <div className="flex items-center justify-between">
            <span className="text-sm font-medium">
              ⚡ {createdShare.name} ({formatBytes(createdShare.total_bytes)})
            </span>
            <Button
              size="sm"
              variant="secondary"
              onClick={() => {
                navigator.clipboard.writeText(createdShare.share_uri);
                setCopied(true);
                setTimeout(() => setCopied(false), 1800);
              }}
            >
              {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
              {copied ? t.copied : t.copyTicket}
            </Button>
          </div>
          <code className="block break-all rounded-lg bg-background/70 p-2 text-[11px] select-all">
            {createdShare.share_uri}
          </code>
        </Card>
      )}

      {/* Receive section */}
      <Card className="space-y-3">
        <div className="flex items-center gap-2 text-sm font-medium">
          <Download className="h-4 w-4 text-primary" /> {t.receiveTitle}
        </div>
        <div className="flex flex-col gap-2 md:flex-row">
          <Input
            className="flex-1"
            placeholder={t.receivePlaceholder}
            value={recvTicket}
            onChange={(e) => setRecvTicket(e.target.value)}
          />
          <Input
            className="md:w-44"
            type="password"
            placeholder={t.policyPassword}
            value={recvPassword}
            onChange={(e) => setRecvPassword(e.target.value)}
          />
          <Button onClick={handleReceive}>{t.receiveBtn}</Button>
        </div>
        {statusMsg && <p className="text-xs text-muted-foreground">{statusMsg}</p>}
      </Card>
    </div>
  );
}

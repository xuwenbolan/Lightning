// Where a refused setting is on the page. The core names the setting it refused with a dotted
// key (`AppError.field`, e.g. `network.proxy.manual_url`); Settings shows the message under
// that field, in its category.

/** Mirrors `SettingsCategory` (SettingsPage.tsx), kept here so this file stays plain logic. */
export type FieldCategory =
  | "general"
  | "files"
  | "clipboard"
  | "network"
  | "storage"
  | "privacy"
  | "updates"
  | "advanced";

/** The element id of each field, by the key the core uses for it. */
export const FIELDS: Record<string, { category: FieldCategory; id: string }> = {
  device_name: { category: "general", id: "set-device-name" },
  display_name: { category: "general", id: "set-display-name" },
  locale: { category: "general", id: "set-locale" },
  theme: { category: "general", id: "set-theme" },
  download_dir: { category: "files", id: "set-download-dir" },
  "receive.auto_accept_max_bytes": { category: "files", id: "set-auto-accept" },
  "clipboard.max_history": { category: "clipboard", id: "set-clip-history" },
  "network.proxy.manual_url": { category: "network", id: "set-proxy-url" },
  "network.proxy.username": { category: "network", id: "set-proxy-user" },
  "network.proxy.password": { category: "network", id: "set-proxy-password" },
  "network.proxy.relay": { category: "network", id: "set-proxy-url" },
  "network.custom_relay_url": { category: "network", id: "set-relay-url" },
  "network.relays": { category: "network", id: "set-relay-add" },
  "network.parallel_streams": { category: "network", id: "set-parallel" },
  "updater.proxy_url": { category: "network", id: "set-updater-proxy" },
  "updater.mirror_prefix": { category: "updates", id: "set-updater-mirror" },
  "updater.custom_endpoint_url": { category: "updates", id: "set-updater-mirror" },
  "bridge.port": { category: "advanced", id: "set-bridge" },
  "storage.endpoint_url": { category: "storage", id: "set-storage-url" },
  "storage.site_url": { category: "storage", id: "set-storage-site" },
  "storage.proxy_url": { category: "storage", id: "set-storage-proxy" },
};

/** The dotted key a rejection names, if any (`AppError.field`). */
export function fieldOf(error: unknown): string | null {
  if (typeof error !== "object" || error === null) return null;
  const { field } = error as { field?: unknown };
  return typeof field === "string" && field !== "" ? field : null;
}

/** The field a refused key belongs to; `null` for a key this page has no field for. */
export const fieldFor = (key: string | null) => (key ? (FIELDS[key] ?? null) : null);

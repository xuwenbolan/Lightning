// How a storage backend is named in Settings when it has no name of its own.
import type { Dictionary } from "../../lib/i18n/index.ts";
import type { StorageBackendConfig } from "../../lib/tauri/index.ts";

/** Its label; else the server's host (and user) so two accounts tell apart; else "New". */
export function storageName(t: Dictionary, backend: StorageBackendConfig): string {
  const label = backend.label.trim();
  if (label !== "") return label;
  let host = "";
  try {
    host = new URL(backend.endpoint_url.trim()).host;
  } catch {
    host = backend.endpoint_url.trim();
  }
  if (host === "") return t.storageNew;
  const user = backend.username.trim();
  return user === "" ? host : `${user}@${host}`;
}

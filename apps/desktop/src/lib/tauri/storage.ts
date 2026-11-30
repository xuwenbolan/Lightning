// Storage backends.
import { invoke } from "@tauri-apps/api/core";
import { call, isTauri, mockStorage } from "./runtime.ts";
import type { StorageBackendConfig, StorageCheck, StorageSettings } from "./types.ts";

export const storageApi = {
  /** The storage backends and where their passwords are kept. Never a password. */
  async storageSettings(): Promise<StorageSettings> {
    if (!isTauri()) {
      return { ...mockStorage(), secret_backend: "memory", fallback_in_use: false };
    }
    return invoke<StorageSettings>("get_storage_settings");
  },
  /**
   * Add (`id` = `NEW_STORAGE_ID`) or change a backend. A non-empty `password` is stored; without
   * one the stored password is kept only while the backend still reaches the same server as the
   * same user.
   */
  saveStorageBackend(
    backend: StorageBackendConfig,
    password: string | null,
    makeDefault: boolean,
  ): Promise<StorageSettings> {
    return call<StorageSettings>("save_storage_backend", {
      backend,
      password: password || null,
      makeDefault,
    });
  },
  deleteStorageBackend(id: string): Promise<StorageSettings> {
    return call<StorageSettings>("delete_storage_backend", { id });
  },
  /** An empty password forgets the stored one. */
  setStoragePassword(id: string, password: string): Promise<StorageSettings> {
    return call<StorageSettings>("set_storage_password", { id, password });
  },
  /** Test settings as typed; without a password the stored one is used under the save rule. */
  testStorage(backend: StorageBackendConfig, password: string | null): Promise<StorageCheck> {
    return call<StorageCheck>("test_storage", { backend, password: password || null });
  },
};

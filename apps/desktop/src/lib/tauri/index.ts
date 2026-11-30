// Hand-written mirror of the Rust serde types and the commands of `src-tauri/src/commands/`.
// The API is split by feature (./<feature>.ts); this joins it back into one `api`.
import { appApi } from "./app.ts";
import { settingsApi } from "./settings.ts";
import { sharesApi } from "./shares.ts";
import { transfersApi } from "./transfers.ts";
import { clipboardApi } from "./clipboard.ts";
import { peopleApi } from "./people.ts";
import { offersApi } from "./offers.ts";
import { phoneApi } from "./phone.ts";
import { storageApi } from "./storage.ts";
import { networkApi } from "./network.ts";
import { eventsApi } from "./events.ts";

export * from "./types.ts";
export { ABSENT, currentWindowLabel, isTauri } from "./runtime.ts";

export const api = {
  ...appApi,
  ...settingsApi,
  ...sharesApi,
  ...transfersApi,
  ...clipboardApi,
  ...peopleApi,
  ...offersApi,
  ...phoneApi,
  ...storageApi,
  ...networkApi,
  ...eventsApi,
};

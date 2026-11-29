// Results that change no visible text near the focus ("Copied", a transfer finishing on another
// page) are spoken through one visually hidden live region, mounted once per window by
// `Announcer`. Visible feedback uses `StatusText`, which is a live region itself.

type Listener = (message: Announcement) => void;

export interface Announcement {
  text: string;
  /** Interrupts whatever is being read; for failures. */
  urgent: boolean;
  /** Makes repeated identical messages distinct, so they are read again. */
  id: number;
}

const listeners = new Set<Listener>();
let nextId = 1;

export function announce(text: string, { urgent = false } = {}): void {
  const message = { text, urgent, id: nextId++ };
  for (const listener of listeners) listener(message);
}

export function onAnnouncement(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

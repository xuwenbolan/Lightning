import { useEffect, useState } from "react";
import { onAnnouncement, type Announcement } from "@/lib/announce";

/**
 * The window's hidden live regions (see lib/announce.ts): one polite, one that interrupts.
 * Mounted once per window, before anything can announce.
 */
export function Announcer() {
  const [polite, setPolite] = useState<Announcement | null>(null);
  const [urgent, setUrgent] = useState<Announcement | null>(null);
  useEffect(
    () => onAnnouncement((message) => (message.urgent ? setUrgent(message) : setPolite(message))),
    [],
  );
  return (
    <>
      {/* The key replaces the node, so the same words twice in a row are read twice. */}
      <div className="sr-only" role="status">
        {polite && <span key={polite.id}>{polite.text}</span>}
      </div>
      <div className="sr-only" role="alert">
        {urgent && <span key={urgent.id}>{urgent.text}</span>}
      </div>
    </>
  );
}

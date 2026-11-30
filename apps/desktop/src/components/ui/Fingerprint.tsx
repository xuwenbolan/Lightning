import { CopyButton } from "@/components/CopyButton";
import { dictionaries, resolveLocale } from "@/lib/i18n";
import { groupedDeviceId } from "@/lib/people";

/**
 * A Device ID as people compare it over the phone: the first 16 hex characters of the node id
 * in four groups, monospaced and selectable. The full id is in the tooltip and, with `copy`,
 * one click away.
 */
export function Fingerprint({
  nodeId,
  copy,
  title,
}: {
  nodeId: string;
  copy?: boolean;
  /** Tooltip; the full id by default. */
  title?: string;
}) {
  // The app writes the UI language on <html>; this keeps the API free of a dictionary.
  const t = dictionaries[resolveLocale(document.documentElement.lang)];
  return (
    <span className="lt-fingerprint">
      <span className="lt-mono lt-selectable" title={title ?? nodeId}>
        {groupedDeviceId(nodeId)}
      </span>
      {copy && <CopyButton t={t} value={nodeId} label={t.peopleCopyDeviceId} />}
    </span>
  );
}

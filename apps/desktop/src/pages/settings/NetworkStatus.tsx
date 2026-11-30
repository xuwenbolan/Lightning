import { Loader2 } from "lucide-react";
import { CopyButton } from "@/components/CopyButton";
import { PushButton, Row, StatusText } from "@/components/ui/primitives";
import type { Dictionary } from "@/lib/i18n";
import type { ConnectionTest, NetworkStatus } from "@/lib/tauri";
import type { Problem } from "@/lib/errors";
import { ErrorText } from "@/components/ErrorText";
import {
  directRules,
  orderedRows,
  statusLines,
  targetLabel,
  testRowText,
  tunCapturesLan,
} from "./network-copy";

/** What the page knows about the network status: not yet, none (no command), or the status. */
export type StatusState = { kind: "loading" } | { kind: "unavailable" } | { kind: "ready"; status: NetworkStatus };

/**
 * The live status under the Proxy pop-up: one line per fact, each a dot and words. Updated by
 * every `network_status` event; a polite live region, so a change is read out once.
 */
export function NetworkStatusRows({
  t,
  state,
  platform,
}: {
  t: Dictionary;
  state: StatusState;
  platform: string;
}) {
  if (state.kind === "loading") {
    return (
      <div className="lt-net-lines" role="status">
        <p className="lt-net-line">
          <Loader2 className="lt-spin h-3.5 w-3.5" aria-hidden />
          {t.netChecking}
        </p>
      </div>
    );
  }
  if (state.kind === "unavailable") {
    return (
      <div className="lt-net-lines" role="status">
        <p className="lt-net-line">
          <span className="lt-dot" aria-hidden />
          {t.netUnavailable}
        </p>
      </div>
    );
  }
  const { status } = state;
  const lanCaptured = tunCapturesLan(status);
  return (
    <div className="lt-net-lines" role="status">
      {statusLines(t, status).map((line) => (
        <p key={line.text} className="lt-net-line" data-tone={line.tone}>
          <span className="lt-dot" data-tone={line.tone} aria-hidden />
          {line.text}
        </p>
      ))}
      {lanCaptured && (
        <>
          <p className="lt-net-line" data-tone="danger">
            <span className="lt-dot" data-tone="danger" aria-hidden />
            {t.netTunLan}
          </p>
          <details className="lt-disclosure lt-net-rules">
            <summary>{t.netTunRules}</summary>
            <p className="lt-net-rules-note">{t.netTunRulesNote}</p>
            {directRules(platform).map((rule) => (
              <div key={rule.app} className="lt-net-rule">
                <span className="lt-net-rule-app">{rule.app}</span>
                <code className="lt-mono lt-selectable lt-truncate" title={rule.line}>
                  {rule.line}
                </code>
                <CopyButton t={t} value={rule.line} label={`${t.copyValue}: ${rule.app}`} />
              </div>
            ))}
          </details>
        </>
      )}
    </div>
  );
}

/**
 * "Test Connection" and its results: relay, cloud storage (when set up), updates, each with
 * the route it took and how long it took, or why it failed.
 */
export function ConnectionTestRow({
  t,
  running,
  result,
  problem,
  onRun,
}: {
  t: Dictionary;
  running: boolean;
  result: ConnectionTest | null;
  problem: Problem | null;
  onRun: () => void;
}) {
  return (
    <Row
      label={t.netTest}
      description={
        problem ? (
          <ErrorText t={t} problem={problem} />
        ) : result && !running ? (
          <table className="lt-net-table">
            <tbody>
              {orderedRows(result.rows).map((row) => {
                const cell = testRowText(t, row);
                return (
                  <tr key={row.target}>
                    <th scope="row">{targetLabel(t, row.target)}</th>
                    <td>
                      {cell.tone === "danger" ? (
                        <StatusText tone="danger" live={false}>
                          {cell.text}
                        </StatusText>
                      ) : (
                        cell.text
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        ) : undefined
      }
    >
      <PushButton disabled={running} onClick={onRun}>
        {running ? t.netTesting : t.netTest}
      </PushButton>
    </Row>
  );
}

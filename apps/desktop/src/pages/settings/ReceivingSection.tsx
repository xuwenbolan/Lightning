import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { SizeField } from "@/components/ui/SizeField";
import {
  Group,
  PushButton,
  Row,
  Section,
  Select,
  StatusText,
  Toggle,
} from "@/components/ui/primitives";
import { isTauri, type RequestPolicy } from "@/lib/tauri";
import type { SectionContext } from "./shared";

const POLICIES: RequestPolicy[] = ["people_and_senders", "people_and_recent", "people", "nobody"];

/** Settings > Receiving: where files go, who may ask to send them, and what needs no asking. */
export function ReceivingSection({
  t,
  draft,
  apply,
  fieldError,
}: Pick<SectionContext, "t" | "draft" | "apply" | "fieldError">) {
  const [sizeProblem, setSizeProblem] = useState<string | null>(null);
  const policyLabel: Record<RequestPolicy, string> = {
    people_and_senders: t.requestsPeopleAndSenders,
    people_and_recent: t.requestsPeopleAndRecent,
    people: t.requestsPeople,
    nobody: t.requestsNobody,
  };
  return (
    <>
      <Section>
        <Group>
          <Row
            label={t.downloadFolder}
            description={fieldError("download_dir") ?? draft.download_dir}
          >
            <PushButton
              id="set-download-dir"
              onClick={async () => {
                if (!isTauri()) return;
                const dir = await open({ directory: true, defaultPath: draft.download_dir });
                if (typeof dir === "string") apply((c) => ({ ...c, download_dir: dir }));
              }}
            >
              {t.changeFolder}
            </PushButton>
          </Row>
          <Row label={t.notifyReceived} description={t.notifyReceivedDesc}>
            <Toggle
              label={t.notifyReceived}
              checked={draft.notifications.transfer_received}
              onChange={(v) => apply((c) => ({ ...c, notifications: { transfer_received: v } }))}
            />
          </Row>
        </Group>
      </Section>
      <Section>
        <Group>
          <Row
            label={<label htmlFor="set-requests-from">{t.requestsFrom}</label>}
            description={t.requestsFromDesc}
          >
            <Select
              id="set-requests-from"
              value={draft.receive.requests_from}
              onChange={(e) =>
                apply((c) => ({
                  ...c,
                  receive: { ...c.receive, requests_from: e.target.value as RequestPolicy },
                }))
              }
            >
              {POLICIES.map((policy) => (
                <option key={policy} value={policy}>
                  {policyLabel[policy]}
                </option>
              ))}
            </Select>
          </Row>
          <Row
            label={<label htmlFor="set-auto-accept">{t.autoAcceptMax}</label>}
            description={
              fieldError("receive.auto_accept_max_bytes") ??
              (sizeProblem ? (
                <StatusText tone="danger">{sizeProblem}</StatusText>
              ) : (
                t.autoAcceptMaxDesc
              ))
            }
          >
            <SizeField
              id="set-auto-accept"
              label={t.autoAcceptMax}
              bytes={draft.receive.auto_accept_max_bytes}
              invalidText={t.sizeInvalid}
              onInvalid={setSizeProblem}
              onChange={(bytes) =>
                apply((c) => ({ ...c, receive: { ...c.receive, auto_accept_max_bytes: bytes } }))
              }
            />
          </Row>
        </Group>
      </Section>
    </>
  );
}

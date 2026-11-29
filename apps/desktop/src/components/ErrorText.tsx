import { useId, useState } from "react";
import { ChevronRight } from "lucide-react";
import { StatusText } from "@/components/ui/primitives";
import { problemText, showsDetailByDefault, type Problem } from "@/lib/errors";
import type { Dictionary } from "@/lib/i18n";

/**
 * A failure in the user's language, with the raw text from the core one click away. Every
 * place that reports a failure renders this, so the same failure reads the same everywhere.
 * `live={false}` for failures of the past (history rows), which must not be announced.
 */
export function ErrorText({
  t,
  problem,
  text,
  live,
  className,
}: {
  t: Dictionary;
  problem: Problem;
  /** What failed, when the caller knows better than the code (the updater's step). */
  text?: string;
  live?: boolean;
  className?: string;
}) {
  return (
    <StatusText tone="danger" live={live} className={className}>
      {text ?? problemText(t, problem)}
      {problem.detail && (
        <Detail
          // A different failure starts from its own default again.
          key={`${problem.code}:${problem.detail}`}
          label={t.errorDetails}
          text={problem.detail}
          initiallyOpen={text === undefined && showsDetailByDefault(problem)}
        />
      )}
    </StatusText>
  );
}

// Built from a button and a span rather than <details>: the text sits inside paragraphs and
// row descriptions, where only phrasing content is valid.
function Detail({
  label,
  text,
  initiallyOpen,
}: {
  label: string;
  text: string;
  initiallyOpen: boolean;
}) {
  const [open, setOpen] = useState(initiallyOpen);
  const id = useId();
  return (
    <>
      <button
        type="button"
        className="lt-status-more"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => setOpen(!open)}
      >
        {label}
        <ChevronRight className="lt-chevron" strokeWidth={2.25} aria-hidden />
      </button>
      {open && (
        <span id={id} className="lt-status-detail" lang="en">
          {text}
        </span>
      )}
    </>
  );
}

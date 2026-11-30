import { useEffect, useRef, useState } from "react";
import { announce } from "@/lib/announce";
import { dictionaries, fmt, resolveLocale } from "@/lib/i18n";
import { mmss } from "@/lib/people";

/**
 * Time left until `until`, updated every second in tabular figures. It is not a live region
 * (a screen reader would read every second); pass `minuteLeft` to have one sentence announced
 * when a minute is left. `onExpire` runs once, when the time is up.
 */
export function Countdown({
  until,
  onExpire,
  format = "mmss",
  minuteLeft,
  render,
}: {
  until: string;
  onExpire?: () => void;
  /** `mmss`: "9:41"; `relative`: "9 min" (whole minutes, then "less than a minute"). */
  format?: "mmss" | "relative";
  /** Announced (politely) when one minute is left. */
  minuteLeft?: string;
  /** Wraps the time in a sentence ("Expires in {time}"). */
  render?: (time: string) => string;
}) {
  const end = Date.parse(until);
  const [now, setNow] = useState(() => Date.now());
  const expired = useRef(false);
  const warned = useRef(false);
  const latest = useRef({ onExpire, minuteLeft });
  latest.current = { onExpire, minuteLeft };

  useEffect(() => {
    expired.current = false;
    warned.current = Date.parse(until) - Date.now() <= 60_000;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [until]);

  const left = end - now;
  useEffect(() => {
    if (left <= 0 && !expired.current) {
      expired.current = true;
      latest.current.onExpire?.();
    } else if (left <= 60_000 && left > 0 && !warned.current) {
      warned.current = true;
      if (latest.current.minuteLeft) announce(latest.current.minuteLeft);
    }
  }, [left]);

  const time = format === "mmss" ? mmss(left) : relativeLeft(left);
  return (
    <span className="lt-countdown" aria-live="off">
      {render ? render(time) : time}
    </span>
  );
}

function relativeLeft(ms: number): string {
  const t = dictionaries[resolveLocale(document.documentElement.lang)];
  if (ms < 60_000) return t.peopleLessThanMinute;
  const minutes = Math.round(ms / 60_000);
  if (minutes < 60) return fmt(t.peopleMinutes, { n: minutes });
  return fmt(t.peopleHours, { n: Math.round(minutes / 60) });
}

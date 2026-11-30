// A byte count as a person types it: a whole number and a unit (MB / GB), as in "2 GB".

export type SizeUnit = "MB" | "GB";

const UNIT_BYTES: Record<SizeUnit, number> = { MB: 1024 ** 2, GB: 1024 ** 3 };

/** 1 MB, the smallest limit Settings offers. */
export const MIN_SIZE_BYTES = UNIT_BYTES.MB;
/** 1 TB (1024 GB), the largest. */
export const MAX_SIZE_BYTES = 1024 * UNIT_BYTES.GB;

/**
 * `bytes` in the largest unit that shows it as a whole number ("2048 MB" reads as "2 GB"), so
 * a stored value comes back the way it was typed. A value that is a whole number of neither
 * is rounded to whole MB.
 */
export function splitBytes(bytes: number): { value: number; unit: SizeUnit } {
  if (bytes >= UNIT_BYTES.GB && bytes % UNIT_BYTES.GB === 0) {
    return { value: bytes / UNIT_BYTES.GB, unit: "GB" };
  }
  return { value: Math.max(1, Math.round(bytes / UNIT_BYTES.MB)), unit: "MB" };
}

/**
 * The bytes for what was typed, or null when it is not a size between `min` and `max`: a
 * whole number of 1 to 1024 in its unit, nothing else (no "1.5", no "2 GB" in the number box).
 */
export function joinBytes(
  raw: string,
  unit: SizeUnit,
  min = MIN_SIZE_BYTES,
  max = MAX_SIZE_BYTES,
): number | null {
  const text = raw.trim();
  if (!/^\d{1,4}$/.test(text)) return null;
  const bytes = Number(text) * UNIT_BYTES[unit];
  return bytes >= min && bytes <= max ? bytes : null;
}

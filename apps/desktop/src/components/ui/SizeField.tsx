import { useEffect, useState } from "react";
import { isImeEnter } from "@/lib/utils";
import { joinBytes, splitBytes, type SizeUnit } from "@/lib/size";
import { Field, Select } from "./primitives";

/**
 * A size limit: a whole number and MB / GB. The number is committed when the field loses focus
 * or on Return, the unit as soon as it is picked; `onChange` only ever gets a valid size. While
 * the text is not one, `invalidText` is reported through `onInvalid` and nothing is saved.
 */
export function SizeField({
  bytes,
  onChange,
  onInvalid,
  min,
  max,
  id,
  label,
  invalidText,
}: {
  bytes: number;
  onChange: (bytes: number) => void;
  onInvalid?: (message: string | null) => void;
  min?: number;
  max?: number;
  id: string;
  label: string;
  invalidText: string;
}) {
  const saved = splitBytes(bytes);
  const [text, setText] = useState(String(saved.value));
  const [unit, setUnit] = useState<SizeUnit>(saved.unit);
  const [invalid, setInvalid] = useState(false);

  // A save elsewhere (or a refusal) puts the stored value back.
  useEffect(() => {
    const next = splitBytes(bytes);
    setText(String(next.value));
    setUnit(next.unit);
    setInvalid(false);
  }, [bytes]);

  const commit = (raw: string, nextUnit: SizeUnit) => {
    const value = joinBytes(raw, nextUnit, min, max);
    setInvalid(value === null);
    onInvalid?.(value === null ? invalidText : null);
    if (value !== null && value !== bytes) onChange(value);
  };

  return (
    <span className="lt-size-field">
      <Field
        id={id}
        width="xs"
        inputMode="numeric"
        aria-label={label}
        aria-invalid={invalid || undefined}
        value={text}
        onChange={(e) => setText(e.target.value)}
        onBlur={() => commit(text, unit)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !isImeEnter(e)) e.currentTarget.blur();
        }}
      />
      <Select
        aria-label={`${label} (MB / GB)`}
        value={unit}
        onChange={(e) => {
          const next = e.target.value as SizeUnit;
          setUnit(next);
          commit(text, next);
        }}
      >
        <option value="MB">MB</option>
        <option value="GB">GB</option>
      </Select>
    </span>
  );
}

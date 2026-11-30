import { Plus, UserRound } from "lucide-react";
import { initials, isUnnamed } from "@/lib/people";

/**
 * A person's monogram: a neutral disc with their initials. People are round, devices keep
 * their square platform glyph, so the two circles tell apart at a glance. Decorative: the
 * name is always written next to it.
 */
export function Avatar({
  name,
  size,
  suggested,
}: {
  name: string;
  size: 24 | 32 | 48;
  /** A suggestion, not one of the user's People yet: a small "+" at the bottom right. */
  suggested?: boolean;
}) {
  return (
    <span className="lt-avatar" data-size={size} aria-hidden>
      {isUnnamed(name) ? <UserRound className="lt-avatar-glyph" strokeWidth={2} /> : initials(name)}
      {suggested && (
        <span className="lt-avatar-badge">
          <Plus strokeWidth={3} />
        </span>
      )}
    </span>
  );
}

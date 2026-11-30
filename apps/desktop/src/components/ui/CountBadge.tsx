/**
 * A count on a navigation item or a tile (design-w2 8.1): 1 to 99, then "99+". Nothing at 0.
 * The number is decoration; `label` is what assistive technology reads, and the item it sits
 * on should carry the same words in its own name.
 */
export function CountBadge({ count, label }: { count: number; label: string }) {
  if (count <= 0) return null;
  return (
    <span className="lt-badge" role="status" aria-label={label}>
      {count > 99 ? "99+" : count}
    </span>
  );
}

import { useEffect, useState } from "react";

/**
 * `flag`, but only once it has been true for `ms`: a wait that ends quickly shows nothing,
 * instead of a spinner or skeleton that flashes.
 */
export function useDelayed(flag: boolean, ms: number): boolean {
  const [late, setLate] = useState(false);
  useEffect(() => {
    if (!flag) {
      setLate(false);
      return;
    }
    const timer = window.setTimeout(() => setLate(true), ms);
    return () => window.clearTimeout(timer);
  }, [flag, ms]);
  return flag && late;
}

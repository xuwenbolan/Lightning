import { useState } from "react";
import { IconTile } from "@/components/ui/primitives";
import { thumbnailSrc } from "@/lib/tauri";

/** Edge of the tile in CSS px; keep in sync with `.lt-icon-tile[data-size="md"]`. */
const EDGE = 36;

/**
 * A file's real preview, as Finder / Explorer would render it, with the type icon as the
 * placeholder. Falls back to the icon for good when the OS has no preview (or no path).
 */
export function FileThumb({
  path,
  icon: Icon,
}: {
  path: string | null | undefined;
  icon: React.ComponentType<{ strokeWidth?: number }>;
}) {
  const [state, setState] = useState<{ path: string; status: "loaded" | "failed" } | null>(null);
  const status = state && state.path === path ? state.status : "loading";
  if (!path || status === "failed") return <IconTile icon={Icon} size="md" />;

  const px = Math.ceil(EDGE * (window.devicePixelRatio || 1));
  return (
    <span className="lt-icon-tile lt-thumb" data-size="md" data-loaded={status === "loaded"}>
      {status !== "loaded" && <Icon strokeWidth={1.6} />}
      <img
        src={thumbnailSrc(path, px)}
        alt=""
        draggable={false}
        loading="lazy"
        decoding="async"
        onLoad={() => setState({ path, status: "loaded" })}
        onError={() => setState({ path, status: "failed" })}
      />
    </span>
  );
}


// The app icon is the single source of truth for the logo: the same artwork Tauri bundles.
import logoUrl from "../../src-tauri/icons/128x128@2x.png";

export function Logo({ size = 28, className }: { size?: number; className?: string }) {
  return (
    <img
      src={logoUrl}
      width={size}
      height={size}
      alt=""
      draggable={false}
      className={className ? `lt-logo ${className}` : "lt-logo"}
    />
  );
}

/** The core's QR code SVG as an image URL (base64 of its UTF-8 bytes). An image, not inline
 * markup: no HTML sink, and the CSP allows data: images. */
export function svgDataUrl(svg: string): string {
  const bytes = new TextEncoder().encode(svg);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return `data:image/svg+xml;base64,${btoa(binary)}`;
}

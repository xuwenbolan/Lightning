/** @type {import('tailwindcss').Config} */
// Tailwind supplies the reset and a few layout utilities. Colours, radii and type come from the
// design tokens in src/index.css (the .lt-* classes), so the theme is not extended here.
export default {
  // The theme is the `dark` class that App puts on <html>, not the OS media query.
  darkMode: ["class"],
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  plugins: [],
};

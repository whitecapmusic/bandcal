// Reine Kontrastrechnung nach WCAG 2.x. Kein Test.
// Ungültige Eingaben werfen, damit kein Vergleich still mit NaN durchläuft.

export type Rgb = [number, number, number];
export type Color = string | Rgb;

/** `#rgb` oder `#rrggbb` in Kanäle von 0 bis 255. */
export function parseHex(hex: string): Rgb {
  const match = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(hex.trim());
  if (!match) {
    throw new Error(`Keine Hexfarbe: "${hex}"`);
  }
  const digits = match[1].length === 3 ? match[1].replace(/./g, '$&$&') : match[1];
  return [0, 2, 4].map((i) => Number.parseInt(digits.slice(i, i + 2), 16)) as Rgb;
}

function toRgb(color: Color): Rgb {
  if (typeof color === 'string') return parseHex(color);
  if (color.length !== 3 || !color.every((c) => Number.isFinite(c) && c >= 0 && c <= 255)) {
    throw new Error(`Keine RGB-Farbe: ${String(color)}`);
  }
  return color;
}

/** Legt `fg` mit Deckkraft `alpha` in sRGB über die deckende Fläche `bg`. */
export function composite(fg: Color, alpha: number, bg: Color): Rgb {
  if (!Number.isFinite(alpha) || alpha < 0 || alpha > 1) {
    throw new Error(`Deckkraft außerhalb von 0 bis 1: ${alpha}`);
  }
  const top = toRgb(fg);
  const base = toRgb(bg);
  return top.map((c, i) => c * alpha + base[i] * (1 - alpha)) as Rgb;
}

function luminance(color: Color): number {
  const [r, g, b] = toRgb(color).map((c) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** Kontrastverhältnis zweier deckender Farben, 1 bis 21. */
export function contrastRatio(a: Color, b: Color): number {
  const [light, dark] = [luminance(a), luminance(b)].sort((x, y) => y - x);
  return (light + 0.05) / (dark + 0.05);
}

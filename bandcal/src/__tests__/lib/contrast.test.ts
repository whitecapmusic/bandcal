import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, it, expect } from 'vitest';
import { composite, contrastRatio, parseHex, type Rgb } from '@/__tests__/helpers/contrast';
import { STATUS_COLORS, STATUS_COLORS_DARK } from '@/lib/api';

// UX-03: Schrift erreicht auf jeder genutzten Fläche mindestens 4,5:1. Gerechnet
// wird mit den Werten aus der echten index.css, nicht mit Kopien im Test.
// `index.css?raw` liefert in Vitest einen leeren String, deshalb readFileSync.

const css = readFileSync(resolve(process.cwd(), 'src/index.css'), 'utf8')
  .replace(/\/\*[\s\S]*?\*\//g, '')
  .replace(/\r\n/g, '\n');

type Mode = 'light' | 'dark';

/** Die Variablen eines Blocks, der am Zeilenanfang mit `selector {` beginnt. */
function declarations(selector: ':root' | '.dark'): Map<string, string> {
  const block = new RegExp(`^${selector.replace('.', '\\.')}\\s*\\{([^{}]*)\\}`, 'm').exec(css);
  if (!block) throw new Error(`Block ${selector} fehlt in index.css`);
  return new Map(
    [...block[1].matchAll(/(--[\w-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]),
  );
}

const root = declarations(':root');
const themes: Record<Mode, Map<string, string>> = {
  light: root,
  dark: new Map([...root, ...declarations('.dark')]),
};

/** Löst einen Token samt `var()`-Verweisen zu einer Farbe auf. */
function token(mode: Mode, name: string): Rgb {
  const value = themes[mode].get(name);
  if (value === undefined) throw new Error(`Token ${name} fehlt in index.css (${mode})`);
  const reference = /^var\((--[\w-]+)\)$/.exec(value);
  return reference ? token(mode, reference[1]) : parseHex(value);
}

/** `primary` oder `primary/10`: der Token, mit Alpha auf die Fläche darunter gelegt. */
function surface(mode: Mode, notation: string, below: string): Rgb {
  const [name, percent = '100'] = notation.split('/');
  const top = token(mode, `--${name}`);
  return percent === '100' ? top : composite(top, Number(percent) / 100, token(mode, `--${below}`));
}

/** Schrift-Token, Fläche und, bei Alpha, die Fläche darunter (sonst card, ohne Wirkung). */
type Pair = [text: string, on: string, below?: string];

const PAIRS: Pair[] = [
  ['primary-foreground', 'primary'],
  ['primary-foreground', 'primary/90', 'background'],
  ['primary-foreground', 'primary/90', 'card'],
  ['accent-foreground', 'accent'],
  ['sidebar-accent-foreground', 'sidebar-accent'],
  ['destructive-foreground', 'destructive'],
  ['destructive-foreground', 'destructive/90', 'background'],
  ['destructive-foreground', 'destructive/90', 'card'],
  ['primary-text', 'background'],
  ['primary-text', 'card'],
  ['primary-text', 'muted'],
  ['primary-text', 'sidebar'],
  ['primary-text', 'primary/10', 'card'],
  ['primary-text', 'primary/10', 'sidebar'],
  ['destructive-text', 'background'],
  ['destructive-text', 'card'],
  ['destructive-text', 'destructive/10', 'card'],
  ['muted-text', 'background'],
  ['muted-text', 'card'],
  ['muted-text', 'muted'],
  ['muted-text', 'sidebar'],
];

describe.each(['light', 'dark'] as const)('Kontrast der Text-Tokens (%s)', (mode) => {
  const cases = PAIRS.map(([text, on, below = 'card']) => ({
    text,
    on,
    below,
    label: on.includes('/') ? `${on} über ${below}` : on,
  }));

  it.each(cases)('$text auf $label mindestens 4,5:1', ({ text, on, below }) => {
    const ratio = contrastRatio(token(mode, `--${text}`), surface(mode, on, below));

    expect(ratio).toBeGreaterThanOrEqual(4.5);
  });
});

describe('Kontrastrechnung', () => {
  it('rechnet einen Alpha-Anteil auf die Fläche darunter um', () => {
    const half = surface('light', 'foreground/50', 'card');
    const full = token('light', '--foreground');
    const below = token('light', '--card');

    expect(half).toEqual(full.map((c, i) => (c + below[i]) / 2));
  });

  it('bricht bei unbekanntem Token mit dessen Namen ab', () => {
    expect(() => token('light', '--gibt-es-nicht')).toThrow('--gibt-es-nicht');
    expect(() => token('dark', '--gibt-es-nicht')).toThrow('--gibt-es-nicht');
  });

  it('wirft bei ungültiger Eingabe, statt NaN zu liefern', () => {
    expect(() => parseHex('rot')).toThrow('rot');
    expect(() => composite('#000000', Number.NaN, '#ffffff')).toThrow();
    expect(() => contrastRatio([Number.NaN, 0, 0], '#ffffff')).toThrow();
  });
});

describe('Statusfarben', () => {
  it('bleiben unverändert', () => {
    expect(STATUS_COLORS).toEqual({
      TENTATIVE: '#16A34A',
      NEGOTIATING: '#CA8A04',
      CONFIRMED: '#DC2626',
      CANCELLED: '#171717',
    });
    expect(STATUS_COLORS_DARK).toEqual({ CANCELLED: '#E5E5E5' });
  });
});

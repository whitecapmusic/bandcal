import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { compile } from 'tailwindcss';
import { describe, it, expect, beforeAll } from 'vitest';

// UX-03: Schrift hat eigene Tokens, Flächen und Ränder bleiben. Tailwind löst
// text-* zuerst über --text-color-* auf. Das ist nicht dokumentiert, deshalb wird
// hier die echte index.css kompiliert.
// UX-08: reduced motion.

const read = (path: string) => readFileSync(resolve(process.cwd(), path), 'utf8');
const source = read('src/index.css');

const STYLESHEETS: Record<string, string> = {
  tailwindcss: 'node_modules/tailwindcss/index.css',
  'tw-animate-css': 'node_modules/tw-animate-css/dist/tw-animate.css',
};

const CANDIDATES = [
  'text-primary',
  'bg-primary',
  'border-primary',
  'text-primary-foreground',
  'text-destructive',
  'text-destructive-foreground',
  'text-sidebar-accent',
  'bg-sidebar-accent',
  'text-muted-foreground',
  'placeholder:text-muted-foreground',
  'hover:text-muted-foreground',
  'text-muted-foreground/40',
  'bg-muted-foreground/30',
  'border-muted-foreground',
  'hover:border-muted-foreground',
];

let output = '';

beforeAll(async () => {
  const compiler = await compile(source, {
    base: resolve(process.cwd(), 'src'),
    loadStylesheet: (id) => {
      const file = STYLESHEETS[id];
      if (!file) throw new Error(`Unbekanntes Stylesheet: ${id}`);
      const path = resolve(process.cwd(), file);
      return Promise.resolve({ path, base: resolve(path, '..'), content: read(file) });
    },
  });
  output = compiler.build(CANDIDATES);
});

/** Inhalt der einen Regel mit genau diesem Selektor, samt verschachtelter Blöcke. */
function ruleBody(css: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const matches = [...css.matchAll(new RegExp(`(?<=^\\s*)${escaped}\\s*\\{`, 'gm'))];
  if (matches.length !== 1) {
    throw new Error(`Regel "${selector}" ${matches.length}-mal gefunden statt einmal`);
  }
  const start = matches[0].index + matches[0][0].length;
  let depth = 1;
  for (let i = start; i < css.length; i++) {
    if (css[i] === '{') depth++;
    if (css[i] === '}' && --depth === 0) return css.slice(start, i);
  }
  throw new Error(`Regel "${selector}" ist nicht geschlossen`);
}

/** Alle Farbvariablen, die eine Regel benutzt. */
function variablesOf(selector: string): string[] {
  const names = [...ruleBody(output, selector).matchAll(/var\((--[\w-]+)/g)].map((m) => m[1]);
  return [...new Set(names.filter((name) => !name.startsWith('--tw-')))];
}

describe('Text-Tokens im kompilierten CSS', () => {
  it.each([
    ['.text-primary', '--primary-text'],
    ['.bg-primary', '--primary'],
    ['.border-primary', '--primary'],
    ['.text-primary-foreground', '--primary-foreground'],
    ['.text-destructive', '--destructive-text'],
    ['.text-destructive-foreground', '--destructive-foreground'],
    ['.text-sidebar-accent', '--primary-text'],
    ['.bg-sidebar-accent', '--sidebar-accent'],
  ])('%s nutzt %s', (selector, variable) => {
    expect(variablesOf(selector)).toEqual([variable]);
  });

  it.each([
    '.text-muted-foreground',
    '.placeholder\\:text-muted-foreground',
    '.hover\\:text-muted-foreground',
    '.text-muted-foreground\\/40',
  ])('graue Schrift %s nutzt --muted-text', (selector) => {
    expect(variablesOf(selector)).toEqual(['--muted-text']);
  });

  it.each([
    '.bg-muted-foreground\\/30',
    '.border-muted-foreground',
    '.hover\\:border-muted-foreground',
    '::-webkit-scrollbar-thumb:hover',
  ])('Fläche oder Rand %s behält --muted-foreground', (selector) => {
    expect(variablesOf(selector)).toEqual(['--muted-foreground']);
  });
});

describe('reduced motion', () => {
  const css = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\r\n/g, '\n');
  const query = '@media (prefers-reduced-motion: reduce)';

  it('steht hinter der globalen Transition und hinter .page-enter, außerhalb jedes @layer', () => {
    const media = css.indexOf(query);
    const transition = css.indexOf('transition-property: background-color');
    const pageEnter = css.indexOf('animation: page-fade-in');

    expect(transition).toBeGreaterThan(-1);
    expect(pageEnter).toBeGreaterThan(-1);
    expect(media).toBeGreaterThan(transition);
    expect(media).toBeGreaterThan(pageEnter);
    const before = css.slice(0, media);
    expect(before.split('{').length).toBe(before.split('}').length);
  });

  const rules = () =>
    [...ruleBody(css, query).matchAll(/([^{}]+)\{([^{}]*)\}/g)].map((m) => [
      m[1].trim().replace(/\s+/g, ' '),
      m[2].trim(),
    ]);

  /** Ob eine Regel des Blocks ein Element mit diesen Klassen die Animation nimmt. */
  function stopsAnimation(className: string): boolean {
    const element = document.createElement('div');
    element.className = className;
    return rules()
      .filter(([, body]) => body.includes('animation'))
      .some(([selector]) => element.matches(selector));
  }

  it('schaltet Transition, Überblendung und Zieranimationen ab', () => {
    expect(rules()).toEqual([
      ['*, *::before, *::after', 'transition-property: none;'],
      ['.icon-crossfade', 'transition-property: none;'],
      ['.page-enter', 'animation: none;'],
      [
        "[class*='animate-in'], [class*='animate-out'], [class*='animate-pulse']",
        'animation: none;',
      ],
    ]);
  });

  it.each([
    'data-[state=open]:animate-in data-[state=open]:fade-in-0',
    'data-[state=closed]:animate-out',
    'h-9 rounded bg-muted animate-pulse',
  ])('nimmt "%s" die Animation', (className) => {
    expect(stopsAnimation(className)).toBe(true);
  });

  it.each(['animate-spin', 'text-primary animate-spin', 'mr-1 animate-spin'])(
    'lässt den Ladekreis "%s" drehen',
    (className) => {
      expect(stopsAnimation(className)).toBe(false);
    },
  );
});

// UX-11, D-20: Symbole blenden ineinander über.
describe('icon-crossfade', () => {
  const css = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\r\n/g, '\n');
  const before = css.slice(0, css.indexOf('@media (prefers-reduced-motion: reduce)'));

  it('steht hinter der globalen Transition und hinter .page-enter, außerhalb jedes @layer', () => {
    const rule = before.indexOf('.icon-crossfade');

    expect(rule).toBeGreaterThan(before.indexOf('transition-property: background-color'));
    expect(rule).toBeGreaterThan(before.indexOf('animation: page-fade-in'));
    const head = before.slice(0, rule);
    expect(head.split('{').length).toBe(head.split('}').length);
  });

  it('blendet Deckkraft und Größe in 200 ms über', () => {
    const body = ruleBody(before, '.icon-crossfade');

    // Tailwind 4 setzt mit scale-* die Eigenschaft scale, nicht transform.
    expect(body).toContain('transition-property: opacity, scale;');
    expect(body).toContain('transition-duration: 200ms;');
  });
});

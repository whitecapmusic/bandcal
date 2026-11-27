import { describe, expect, it } from 'vitest';

// Guard: UI-Strings tragen echte Umlaute (ä, ö, ü, ß) und keine ASCII-Umschreibung.
// Gescannt wird der Quelltext unter src/ ohne Tests; Kommentare werden ignoriert.

const sources = import.meta.glob<string>('/src/**/*.{ts,tsx}', {
  query: '?raw',
  import: 'default',
  eager: true,
});

const BANNED = [
  'geaendert',
  'geaenderte',
  'geloescht',
  'waehlen',
  'Waehle',
  'ausgewaehlt',
  'auswaehlen',
  'fuer',
  'Fuer',
  'ueber',
  'Aenderung',
  'Aenderungen',
  'Anderungen',
  'geprueft',
  'pruefen',
  'Verschluesselung',
  'Unterstuetzung',
  'muessen',
  'ausgefuellt',
  'ganztaegig',
  'Ganztaegig',
  'schliessen',
  'Schliessen',
  'schliesst',
];

const BANNED_RE = new RegExp(`\\b(${BANNED.join('|')})\\b`);

/** Blockkommentare durch Leerzeichen ersetzen (Zeilenumbrüche bleiben), Zeilenkommentare entfernen. */
function stripComments(source: string): string[] {
  const noBlocks = source.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\r\n]/g, ' '));
  return noBlocks.split(/\r?\n/).map((line) => line.replace(/(^|[^:'"`])\/\/.*$/, '$1'));
}

function isScanned(path: string): boolean {
  return !path.includes('/__tests__/') && !/\.test\./.test(path) && !path.startsWith('/src/test/');
}

describe('UI-Strings: echte Umlaute statt ASCII-Umschreibung', () => {
  it('findet in nicht-kommentiertem Quelltext keine Wörter aus der Sperrliste', () => {
    const treffer: string[] = [];
    const scanned = Object.entries(sources).filter(([path]) => isScanned(path));
    expect(scanned.length).toBeGreaterThan(50);

    for (const [path, source] of scanned) {
      stripComments(source).forEach((line, idx) => {
        const m = BANNED_RE.exec(line);
        if (m) treffer.push(`${path}:${idx + 1}: ${m[1]}`);
      });
    }

    expect(treffer).toEqual([]);
  });
});

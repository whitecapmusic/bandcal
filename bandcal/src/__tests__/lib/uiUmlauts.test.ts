import ts from 'typescript';
import { describe, expect, it } from 'vitest';

import guard from '../../../umlaut-guard.json';

// Guard: UI-Strings tragen echte Umlaute (ä, ö, ü, ß) und keine ASCII-Umschreibung.
// Gescannt wird der Quelltext unter src/ ohne Tests; Kommentare werden ignoriert.

const sources = import.meta.glob<string>('/src/**/*.{ts,tsx}', {
  query: '?raw',
  import: 'default',
  eager: true,
});

// Wortliste und Ausnahmen liegen in bandcal/umlaut-guard.json, die auch der Rust-Guard liest (D-32).
//
// Regel für neue Einträge in `words` (O-2 aus 05-UAT: "fur" statt "für", "Empfanger" statt
// "Empfänger"): ganze Wortformen, kein Präfix-Matching, case-sensitiv (Groß-/Kleinform explizit),
// damit die Marke "Uber", englische Wörter (further, furniture) und camelCase-Bezeichner
// (uberMode) nicht anschlagen. Jede Form muss ohne Umlaut KEIN gültiges heutiges Deutsch sein;
// sonst gehört sie in VALID_WITHOUT_UMLAUT (Prüfregel: auch großgeschrieben am Satzanfang, als
// Präteritum/Konjunktiv, Nebensatzform eines trennbaren Verbs, Substantivplural oder flektiertes
// Adjektiv). Einzige bewusste Ausnahme: loschen/Loschen stehen darin, weil die starke
// Präteritumform "losch/loschen" veraltet ist (heute "erlosch") und "Löschen" ein häufiges
// UI-Label ist.

// Formen, die ohne Umlaut gültiges heutiges Deutsch sind und NIE in OMITTED stehen dürfen.
const VALID_WITHOUT_UMLAUT = [
  'konnte',
  'konnten',
  'wurde',
  'wurden',
  'musste',
  'mussten',
  'Wahlen',
  'naher',
  'Zahler',
  'Eintragen',
  'andern',
  'Andern',
  'Gerate',
  'ausfuhren',
  'Ausfuhren',
  'Lange',
  'lange',
  'Hohe',
  'Erhalt',
  'Auswahl',
  'Anhang',
  'Standard',
];

const LISTED_RE = new RegExp(`\\b(${guard.words.join('|')})\\b`, 'g');

/** Liefert das erste Wort der Liste in der Zeile oder null. */
function findListedWord(line: string): string | null {
  const m = new RegExp(LISTED_RE.source).exec(line);
  return m ? m[1] : null;
}

/** Blockkommentare durch Leerzeichen ersetzen (Zeilenumbrüche bleiben), Zeilenkommentare entfernen. */
function stripComments(source: string): string[] {
  const noBlocks = source.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\r\n]/g, ' '));
  return noBlocks.split(/\r?\n/).map((line) => line.replace(/(^|[^:'"`])\/\/.*$/, '$1'));
}

function isScanned(path: string): boolean {
  return !path.includes('/__tests__/') && !/\.test\./.test(path) && !path.startsWith('/src/test/');
}

const scanned = Object.entries(sources).filter(([path]) => isScanned(path));

interface UiText {
  line: number;
  text: string;
}

/** Modulpfade und Schlüssel sind keine Texte der Oberfläche. */
function isSkipped(node: ts.Node): boolean {
  const parent = node.parent;
  if (ts.isImportDeclaration(parent) || ts.isExportDeclaration(parent)) return true;
  if (ts.isCallExpression(parent)) return parent.expression.kind === ts.SyntaxKind.ImportKeyword;
  if (ts.isLiteralTypeNode(parent)) return ts.isImportTypeNode(parent.parent);
  return (
    (ts.isPropertyAssignment(parent) ||
      ts.isPropertySignature(parent) ||
      ts.isPropertyDeclaration(parent)) &&
    parent.name === node
  );
}

/**
 * Alle Texte eines Quelltexts aus dem Syntaxbaum: Strings, Template-Teile und JSX-Text.
 * Bezeichner, Kommentare und Attributnamen sind keine solchen Knoten.
 */
function uiTexts(source: string, kind: ts.ScriptKind = ts.ScriptKind.TSX): UiText[] {
  const file = ts.createSourceFile('quelle.tsx', source, ts.ScriptTarget.Latest, true, kind);
  const texts: UiText[] = [];
  const visit = (node: ts.Node) => {
    const isText =
      ts.isStringLiteralLike(node) ||
      ts.isTemplateHead(node) ||
      ts.isTemplateMiddle(node) ||
      ts.isTemplateTail(node) ||
      ts.isJsxText(node);
    if (isText && node.text.trim() !== '' && !isSkipped(node)) {
      // JsxText beginnt bei pos: getStart() würde die führenden Zeilenumbrüche überspringen.
      const start = ts.isJsxText(node) ? node.pos : node.getStart(file);
      texts.push({ line: file.getLineAndCharacterOfPosition(start).line + 1, text: node.text });
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  return texts;
}

/** Jedes Wort der Texte mit der Zeile, in der es steht. */
function words(texts: UiText[]): { line: number; word: string }[] {
  return texts.flatMap(({ line, text }) =>
    [...text.matchAll(/[A-Za-zÄÖÜäöüß]+/g)].map((m) => ({
      line: line + text.slice(0, m.index).split('\n').length - 1,
      word: m[0],
    })),
  );
}

// `.ts` nicht als TSX lesen: `<T>(x: T) => x` gälte dort als JSX und verschluckte den Rest.
const parsed = scanned.map(
  ([path, source]) =>
    [path, uiTexts(source, path.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS)] as const,
);

/** `ae`, `oe` oder `ue`; `ue` nach Vokal oder q ist gewöhnliches Deutsch („neue“, „Quelle“). */
const TRANSCRIBED_RE = /[ao]e|(?<![aeiouäöüq])ue/;

function isTranscribed(word: string): boolean {
  const lower = word.toLowerCase();
  if (guard.allow.exact.includes(lower)) return false;
  if (guard.allow.prefix.some((p) => lower.startsWith(p))) return false;
  return TRANSCRIBED_RE.test(lower);
}

/** Umschreibungen in den Texten eines Quelltexts, auch ohne Listeneintrag (D-32). */
function transcriptionHits(source: string): string[] {
  return words(uiTexts(source))
    .map(({ word }) => word)
    .filter(isTranscribed);
}

const FORMAL = ['Sie', 'Ihr', 'Ihre', 'Ihren', 'Ihrem', 'Ihrer', 'Ihres', 'Ihnen'];

interface Allowed {
  path: string;
  count: number;
  reason: string;
}

/** „Sie“ und „Ihr“ in der dritten Person: Datei, genaue Zahl der Vorkommen, Bezug. */
const THIRD_PERSON_ALLOWED: Allowed[] = [
  {
    path: '/src/components/events/CancelDialog.tsx',
    count: 2,
    reason: '„Sie“ meint die Absage-E-Mail',
  },
  {
    path: '/src/components/layout/AppShell.tsx',
    count: 1,
    reason: '„Sie“ meint die importierten Passwörter',
  },
  {
    path: '/src/components/settings/BackupSection.tsx',
    count: 1,
    reason: '„Sie entstehen automatisch“ meint die Sicherungen',
  },
  {
    path: '/src/components/settings/GeneralTab.tsx',
    count: 1,
    reason: '„Sie enthalten“ meint die Einladungen und Absagen',
  },
  {
    path: '/src/hooks/useSyncState.tsx',
    count: 1,
    reason: '„Sie fehlen“ meint die nicht abgesagten Termine',
  },
];

describe('UI-Strings: echte Umlaute statt ASCII-Umschreibung', () => {
  it('findet in nicht-kommentiertem Quelltext keine Wörter aus der Sperrliste', () => {
    const treffer: string[] = [];
    expect(scanned.length).toBeGreaterThan(50);

    for (const [path, source] of scanned) {
      stripComments(source).forEach((line, idx) => {
        for (const m of line.matchAll(LISTED_RE)) treffer.push(`${path}:${idx + 1}: ${m[1]}`);
      });
    }

    expect(treffer).toEqual([]);
  });

  it('Detektor erkennt weggelassene Umlaute und verschont Englisch/Bezeichner', () => {
    const positive = [
      'Anbieter auswahlen...',
      'Preset auswahlen, um Host, Port und Verschlusselung automatisch auszufullen.',
      'Verschlusselung',
      'Empfanger',
      'empfanger@example.de',
      'ein Empfanger mussen',
      'ausgefullt sein.',
      'Wird fur die Darstellung',
      'mit dem SMTP-Absender ubereinstimmen.',
      'Hinzufugen',
    ];
    for (const line of positive) expect(findListedWord(line), line).not.toBeNull();

    const negative = [
      'further',
      'furniture',
      'Uber',
      'const uberMode = true',
      'Termin konnte nicht gespeichert werden',
      'Es wurde keine E-Mail versendet',
      'Der Sync musste abgebrochen werden',
      'Beim Eintragen ist ein Fehler aufgetreten',
      'Auswahl aufheben',
      'ICS-Anhang',
      'Feed entfernen',
      'für',
      'übereinstimmen',
      'Empfänger',
      'Hinzufügen',
      'auswählen',
    ];
    for (const line of negative) expect(findListedWord(line), line).toBeNull();

    for (const form of VALID_WITHOUT_UMLAUT) expect(findListedWord(form), form).toBeNull();

    const overlap = guard.words.filter((w) => VALID_WITHOUT_UMLAUT.includes(w));
    expect(overlap).toEqual([]);
  });

  it.each([
    ['String', "const a = 'Zubehoer fehlt';", ['Zubehoer']],
    ['Template', 'const a = `Die Tuer ${x} ist zu`;', ['Tuer']],
    ['Template-Teile', 'const a = `${x} im Zubehoer ${y} der Tuer`;', ['Zubehoer', 'Tuer']],
    ['JSX-Text', 'const a = <p>\n  Raeume waehlbar\n</p>;', ['Raeume', 'waehlbar']],
    ['Attributwert', 'const a = <input placeholder="Zubehoer" />;', ['Zubehoer']],
  ])('findet Umschreibungen ohne Listeneintrag: %s', (_art, source, expected) => {
    expect(transcriptionHits(source)).toEqual(expected);
    for (const word of expected) expect(guard.words).not.toContain(word);
  });

  it('übergeht Bezeichner, Kommentare, Modulpfade, Schlüssel und Attributnamen', () => {
    const negative = [
      'const zubehoerListe = 1;',
      '// Zubehoer',
      'const a = <p>{/* Zubehoer */}</p>;',
      "import x from './zubehoer';",
      "export * from './zubehoer';",
      "const a = import('./zubehoer');",
      "type A = import('./zubehoer').B;",
      "const a = { 'zubehoer-liste': 1 };",
      'const a = <p data-zubehoer="1" />;',
      "const a = 'neue Quelle, aktuell, Manuell';",
      'const a = <p className="text-blue-500" />;',
    ];
    for (const source of negative) expect(transcriptionHits(source), source).toEqual([]);
  });

  it('findet im Volllauf keine Umschreibung', () => {
    expect(parsed.length).toBeGreaterThan(50);
    expect(parsed.reduce((sum, [, texts]) => sum + texts.length, 0)).toBeGreaterThan(1000);

    const treffer = parsed.flatMap(([path, texts]) =>
      words(texts)
        .filter(({ word }) => isTranscribed(word))
        .map(({ line, word }) => `${path}:${line}: ${word}`),
    );
    expect(treffer).toEqual([]);
  });
});

describe('UI-Strings: Du-Anrede (D-33)', () => {
  // Imperative ohne „Sie“ („Greifen“) erkennt diese Suche nicht.
  it('siezt nirgends, außer „Sie“ und „Ihr“ meinen Sachen', () => {
    const hits = new Map(
      parsed.map(([path, texts]) => [
        path,
        words(texts).filter(({ word }) => FORMAL.includes(word)),
      ]),
    );
    const paths = new Set([...hits.keys(), ...THIRD_PERSON_ALLOWED.map((a) => a.path)]);

    // Die Zahl muss genau stimmen: auch eine weggefallene Stelle wird gemeldet, sonst könnte eine
    // neue unbemerkt ihren Platz einnehmen.
    const treffer = [...paths].flatMap((path) => {
      const found = hits.get(path) ?? [];
      const expected = THIRD_PERSON_ALLOWED.find((a) => a.path === path)?.count ?? 0;
      if (found.length === expected) return [];
      const note = expected ? ` (${found.length} statt ${expected})` : '';
      if (found.length === 0) return [`${path}${note}`];
      return found.map(({ line, word }) => `${path}:${line}: ${word}${note}`);
    });

    expect(treffer).toEqual([]);
  });
});

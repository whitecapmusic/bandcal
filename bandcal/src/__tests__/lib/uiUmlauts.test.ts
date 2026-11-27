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

const BANNED_RE = new RegExp(`\\b(${BANNED.join('|')})\\b`, 'g');

// Weggelassene Umlaute (O-2 aus 05-UAT): "fur" statt "für", "Empfanger" statt "Empfänger".
// Ganze Wortformen, kein Präfix-Matching, case-sensitiv (Groß-/Kleinform explizit), damit die
// Marke "Uber", englische Wörter (further, furniture) und camelCase-Bezeichner (uberMode) nicht
// anschlagen. Jede Form hier muss ohne Umlaut KEIN gültiges heutiges Deutsch sein; sonst gehört
// sie in VALID_WITHOUT_UMLAUT (Prüfregel: auch großgeschrieben am Satzanfang, als Präteritum/
// Konjunktiv, Nebensatzform eines trennbaren Verbs, Substantivplural oder flektiertes Adjektiv).
// Einzige bewusste Ausnahme: loschen/Loschen bleiben hier, weil die starke Präteritumform
// "losch/loschen" veraltet ist (heute "erlosch") und "Löschen" ein häufiges UI-Label ist.
const OMITTED = [
  'fur',
  'Fur',
  'uber',
  'ubereinstimmen',
  'ubereinstimmt',
  'Ubersicht',
  'uberschreiben',
  'Uberschreiben',
  'uberschrieben',
  'ubernehmen',
  'Ubernehmen',
  'ubertragen',
  'ubersprungen',
  'mussen',
  'Mussen',
  'konnen',
  'Konnen',
  'auswahlen',
  'Auswahlen',
  'ausgewahlt',
  'wahlen',
  'Wahle',
  'Anderung',
  'geandert',
  'Empfanger',
  'empfanger',
  'Schlussel',
  'Verschlusselung',
  'verschlusselt',
  'entschlusselt',
  'loschen',
  'Loschen',
  'geloscht',
  'zuruck',
  'Zuruck',
  'zurucksetzen',
  'Zurucksetzen',
  'ruckgangig',
  'hinzufugen',
  'Hinzufugen',
  'hinzugefugt',
  'einfugen',
  'Einfugen',
  'ungultig',
  'Ungultig',
  'gultig',
  'Gultig',
  'ausfullen',
  'auszufullen',
  'ausgefullt',
  'Gerat',
  'spater',
  'Spater',
  'prufen',
  'Prufen',
  'Prufung',
  'gepruft',
  'offnen',
  'Offnen',
  'geoffnet',
  'ganztagig',
  'Ganztagig',
  'verfugbar',
  'Verfugbar',
  'benotigt',
  'moglich',
  'Moglich',
  'unmoglich',
  'unterstutzt',
  'nachste',
  'nachsten',
  'Nachste',
  'bestatigt',
  'Bestatigt',
  'bestatigen',
  'Bestatigung',
  'Eintrage',
  'Marz',
  'grun',
  'Grun',
  'fruh',
  'fruher',
  'lauft',
  'enthalt',
  'ausgefuhrt',
  'kunftig',
  'Kunftig',
];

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

const OMITTED_RE = new RegExp(`\\b(${OMITTED.join('|')})\\b`, 'g');

/** Liefert das erste Wort mit weggelassenem Umlaut in der Zeile oder null. */
function findOmittedUmlaut(line: string): string | null {
  const m = new RegExp(OMITTED_RE.source).exec(line);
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

describe('UI-Strings: echte Umlaute statt ASCII-Umschreibung', () => {
  it('findet in nicht-kommentiertem Quelltext keine Wörter aus der Sperrliste', () => {
    const treffer: string[] = [];
    const scanned = Object.entries(sources).filter(([path]) => isScanned(path));
    expect(scanned.length).toBeGreaterThan(50);

    for (const [path, source] of scanned) {
      stripComments(source).forEach((line, idx) => {
        for (const re of [BANNED_RE, OMITTED_RE]) {
          for (const m of line.matchAll(re)) treffer.push(`${path}:${idx + 1}: ${m[1]}`);
        }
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
    for (const line of positive) expect(findOmittedUmlaut(line), line).not.toBeNull();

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
    for (const line of negative) expect(findOmittedUmlaut(line), line).toBeNull();

    for (const form of VALID_WITHOUT_UMLAUT) expect(findOmittedUmlaut(form), form).toBeNull();

    const overlap = OMITTED.filter((w) => VALID_WITHOUT_UMLAUT.includes(w));
    expect(overlap).toEqual([]);
  });
});

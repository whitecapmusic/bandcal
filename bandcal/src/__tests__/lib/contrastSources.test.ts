import ts from 'typescript';
import { describe, expect, it } from 'vitest';

// Guard: Die Kontrastregeln aus Phase 14 (D-08, D-09, D-11, D-23, D-24) gelten für den ganzen
// Quelltext, damit sie beim nächsten Umbau nicht verloren gehen.
//
// Regel 1 bis 3 prüfen je Quellzeile. Eine Hover-Fläche und ihre Schrift in getrennten Zeilen
// gilt deshalb als Verstoß: beides gehört in dieselbe Zeile. Getönte Flächen (bg-destructive/10,
// hover:bg-accent/20) und opacity-Klassen erfassen die Regeln nicht.
//
// Regel 4 liest die JSX-Elemente mit dem TypeScript-Parser, weil variant und className in
// verschiedenen Zeilen stehen. Sie sieht nur Klassen, die im Element selbst als Text stehen.

const sources = import.meta.glob<string>('/src/**/*.tsx', {
  query: '?raw',
  import: 'default',
  eager: true,
});

const scanned = Object.entries(sources).filter(
  ([path]) => !path.includes('/__tests__/') && !/\.test\./.test(path),
);

/** Erlaubte abgeschwächte graue Schrift: Datei, Höchstzahl Zeilen, Grund. */
const DIMMED_ALLOWED = [
  {
    path: '/src/components/blockers/MemberLegend.tsx',
    count: 2,
    reason: 'deaktivierter Zustand der Knöpfe „Alle“ und „Keine“',
  },
  {
    path: '/src/components/blockers/BlockerModal.tsx',
    count: 1,
    reason: 'reiner Trennstrich zwischen zwei Knöpfen',
  },
];

interface ClassToken {
  variants: string[];
  utility: string;
}

function parseTokens(text: string): ClassToken[] {
  return text
    .split(/[\s'"`,{}()]+/)
    .filter(Boolean)
    .map((token) => {
      const parts = token.split(':');
      const utility = parts.pop() ?? '';
      return { variants: parts, utility };
    });
}

/** Die ganze Klasse samt Varianten, z. B. "hover:bg-accent". */
function fullName({ variants, utility }: ClassToken): string {
  return [...variants, utility].join(':');
}

/** 1-basierte Nummern der Zeilen, deren Klassen die Bedingung erfüllen. */
function matchingLines(source: string, test: (tokens: ClassToken[]) => boolean): number[] {
  return source.split(/\r?\n/).flatMap((line, idx) => (test(parseTokens(line)) ? [idx + 1] : []));
}

const hasSolidDestructive = (tokens: ClassToken[]) =>
  tokens.some((t) => fullName(t) === 'bg-destructive');

const hasSolidAccentHover = (tokens: ClassToken[]) =>
  tokens.some((t) => fullName(t) === 'hover:bg-accent');

/** Regel 1: weiße Schrift auf voller destructive-Fläche (außer mit dark:). */
function whiteOnDestructive(source: string): number[] {
  return matchingLines(
    source,
    (tokens) =>
      hasSolidDestructive(tokens) &&
      tokens.some((t) => /^text-white(\/\d+)?$/.test(t.utility) && !t.variants.includes('dark')),
  );
}

/** Regel 2: volle Akzent-Hover-Fläche ohne Akzent-Schrift. */
function accentHoverWithoutText(source: string): number[] {
  return matchingLines(
    source,
    (tokens) =>
      hasSolidAccentHover(tokens) &&
      !tokens.some((t) => fullName(t) === 'hover:text-accent-foreground'),
  );
}

/** Regel 3: abgeschwächtes Grau (Ausnahmen prüft der Aufrufer). */
function dimmedMutedText(source: string): number[] {
  return matchingLines(source, (tokens) =>
    tokens.some((t) => /^text-muted-foreground\/\d+$/.test(t.utility)),
  );
}

/** Alle String-Teile unterhalb eines Knotens, auch in cn(...) und Ternären. */
function stringsIn(node: ts.Node): string[] {
  const own = ts.isStringLiteralLike(node) || ts.isTemplateLiteralToken(node) ? [node.text] : [];
  return [...own, ...node.getChildren().flatMap(stringsIn)];
}

/** Alle JSX-Elemente mit variant="outline": Startzeile und Klassen aus className. */
function outlineElements(source: string): { line: number; tokens: ClassToken[] }[] {
  const file = ts.createSourceFile(
    'probe.tsx',
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  const found: { line: number; tokens: ClassToken[] }[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const attribute = (name: string) =>
        node.attributes.properties.filter(ts.isJsxAttribute).find((a) => a.name.getText() === name);
      const variant = attribute('variant');
      if (variant && stringsIn(variant).includes('outline')) {
        const className = attribute('className');
        found.push({
          line: file.getLineAndCharacterOfPosition(node.getStart()).line + 1,
          tokens: className ? parseTokens(stringsIn(className).join(' ')) : [],
        });
      }
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  return found;
}

/**
 * Regel 4: Outline-Knopf mit eigener hover:text-Klasse ohne dark:hover:text. Im Dunkelmodus
 * gewinnt sonst dark:hover:text-foreground aus der Basisvariante in ui/button.tsx.
 */
function outlineHoverWithoutDark(source: string): number[] {
  const isHoverText = (t: ClassToken) =>
    t.variants.includes('hover') && t.utility.startsWith('text-');
  return outlineElements(source)
    .filter(
      ({ tokens }) =>
        tokens.some((t) => isHoverText(t) && !t.variants.includes('dark')) &&
        !tokens.some((t) => isHoverText(t) && t.variants.includes('dark')),
    )
    .map(({ line }) => line);
}

/** Verstöße aller Dateien als "Datei:Zeile". */
function findings(rule: (source: string) => number[]): string[] {
  return scanned.flatMap(([path, source]) => rule(source).map((line) => `${path}:${line}`));
}

describe('Kontrastregeln im Quelltext', () => {
  it('Regel 1: keine weiße Schrift auf voller destructive-Fläche', () => {
    expect(findings(whiteOnDestructive)).toEqual([]);
  });

  it('Regel 2: jede volle Akzent-Hover-Fläche setzt die Akzent-Schrift', () => {
    expect(findings(accentHoverWithoutText)).toEqual([]);
  });

  it('Regel 3: abgeschwächtes Grau nur an den erlaubten Stellen', () => {
    const treffer = scanned.flatMap(([path, source]) => {
      const lines = dimmedMutedText(source);
      const allowed = DIMMED_ALLOWED.find((a) => a.path === path)?.count ?? 0;
      return lines.length > allowed ? lines.map((line) => `${path}:${line}`) : [];
    });
    expect(treffer).toEqual([]);
  });

  it('Regel 4: Outline-Knöpfe mit eigener Hover-Schrift setzen sie auch für dunkel', () => {
    expect(findings(outlineHoverWithoutDark)).toEqual([]);
  });

  it('Reichweite: der Scan sieht die bekannten Flächen und Knöpfe', () => {
    const count = (test: (tokens: ClassToken[]) => boolean) =>
      findings((source) => matchingLines(source, test)).length;

    expect(count(hasSolidAccentHover)).toBeGreaterThanOrEqual(20);
    expect(count(hasSolidDestructive)).toBeGreaterThanOrEqual(10);
    expect(scanned.flatMap(([, source]) => outlineElements(source)).length).toBeGreaterThanOrEqual(
      10,
    );
  });

  it('Selbsttest Regel 1', () => {
    expect(whiteOnDestructive('className="bg-destructive text-white"')).toEqual([1]);
    expect(whiteOnDestructive("a\n'text-white hover:x bg-destructive',")).toEqual([2]);
    expect(whiteOnDestructive('className="bg-destructive/10 text-white"')).toEqual([]);
    expect(whiteOnDestructive('className="bg-destructive dark:text-white"')).toEqual([]);
    expect(whiteOnDestructive('className="hover:bg-destructive text-white"')).toEqual([]);
  });

  it('Selbsttest Regel 2', () => {
    expect(accentHoverWithoutText('className="p-1 hover:bg-accent"')).toEqual([1]);
    expect(
      accentHoverWithoutText('className="hover:bg-accent dark:hover:text-accent-foreground"'),
    ).toEqual([1]);
    expect(accentHoverWithoutText("'hover:bg-accent',\n'hover:text-accent-foreground',")).toEqual([
      1,
    ]);
    expect(
      accentHoverWithoutText('className="hover:bg-accent hover:text-accent-foreground"'),
    ).toEqual([]);
    expect(accentHoverWithoutText('className="hover:bg-accent/20"')).toEqual([]);
  });

  it('Selbsttest Regel 3', () => {
    expect(dimmedMutedText('className="text-muted-foreground/40"')).toEqual([1]);
    expect(dimmedMutedText("!x && 'dark:text-muted-foreground/30',")).toEqual([1]);
    expect(dimmedMutedText('className="text-muted-foreground disabled:opacity-50"')).toEqual([]);
  });

  it('Selbsttest Regel 4', () => {
    const button = (props: string) => `const x = (
  <Button
    ${props}
  >
    Trennen
  </Button>
);`;
    const arrow = 'variant="outline"\n    onClick={() => setOpen(true)}\n    ';

    expect(outlineHoverWithoutDark(button(`${arrow}className="hover:text-red-400"`))).toEqual([2]);
    expect(
      outlineHoverWithoutDark(
        button(`${arrow}className={cn('w-full', busy && 'hover:text-red-400')}`),
      ),
    ).toEqual([2]);
    expect(
      outlineHoverWithoutDark(
        button(`${arrow}className="hover:text-red-400 dark:hover:text-red-400"`),
      ),
    ).toEqual([]);
    expect(
      outlineHoverWithoutDark(button('variant="ghost" className="hover:text-red-400"')),
    ).toEqual([]);
    expect(outlineHoverWithoutDark(button(`${arrow}className="text-red-400"`))).toEqual([]);
  });
});

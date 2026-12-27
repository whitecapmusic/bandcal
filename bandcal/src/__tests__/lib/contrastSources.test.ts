import ts from 'typescript';
import { describe, expect, it } from 'vitest';

// Guard: Die Kontrastregeln aus Phase 14 (D-08, D-09, D-11, D-23, D-24) gelten für den ganzen
// Quelltext, damit sie beim nächsten Umbau nicht verloren gehen.
//
// Regel 1 liest die Klassen mit dem TypeScript-Parser und prüft den ganzen Ausdruck: ein
// className-Attribut, ein cn(...)-Aufruf, bei cva Basis plus je eine Variante oder sonst ein
// einzelner String bzw. Template-String. Alle Zweige eines Ausdrucks zählen zusammen. Ein
// <Button variant="destructive"> bringt die Fläche der Variante mit.
//
// Regel 2 und 3 prüfen je Quellzeile. Eine Hover-Fläche und ihre Schrift in getrennten Zeilen
// gilt deshalb als Verstoß: beides gehört in dieselbe Zeile.
//
// Regel 4 liest die JSX-Elemente, weil variant und className in verschiedenen Zeilen stehen.
//
// Nicht erfasst: Klassen, die erst über Konstanten oder Variablen aus mehreren Ausdrücken
// zusammenkommen, "+"-Verkettungen, buttonVariants() an fremden Elementen, inline style,
// die !-Schreibweise, group-hover/data-[...] statt hover, getönte Flächen (bg-destructive/10,
// hover:bg-accent/20) und opacity-Klassen.

const sources = import.meta.glob<string>('/src/**/*.tsx', {
  query: '?raw',
  import: 'default',
  eager: true,
});

const scanned = Object.entries(sources).filter(
  ([path]) => !path.includes('/__tests__/') && !/\.test\./.test(path),
);

interface Allowed {
  path: string;
  count: number;
  reason: string;
}

/** Erlaubte abgeschwächte graue Schrift: Datei, genaue Zahl der Zeilen, Grund. */
const DIMMED_ALLOWED: Allowed[] = [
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

/** Erlaubte eigene Hover-Schrift an Outline- und Ghost-Knöpfen. */
const BUTTON_HOVER_ALLOWED: Allowed[] = [
  {
    path: '/src/components/layout/Header.tsx',
    count: 1,
    reason: 'Theme-Umschalter ist ein reiner Icon-Knopf, 3:1 genügt (hell 7,8, dunkel 3,8)',
  },
];

interface ClassToken {
  variants: string[];
  utility: string;
  line: number;
}

function parseTokens(text: string, line: number): ClassToken[] {
  return text
    .split(/[\s'"`,{}()]+/)
    .filter(Boolean)
    .map((token) => {
      const parts = token.split(':');
      const utility = parts.pop() ?? '';
      return { variants: parts, utility, line };
    });
}

/** Die ganze Klasse samt Varianten, z. B. "hover:bg-accent". */
function fullName({ variants, utility }: ClassToken): string {
  return [...variants, utility].join(':');
}

/** 1-basierte Nummern der Zeilen, deren Klassen die Bedingung erfüllen. */
function matchingLines(source: string, test: (tokens: ClassToken[]) => boolean): number[] {
  return source
    .split(/\r?\n/)
    .flatMap((line, idx) => (test(parseTokens(line, idx + 1)) ? [idx + 1] : []));
}

const hasSolidAccentHover = (tokens: ClassToken[]) =>
  tokens.some((t) => fullName(t) === 'hover:bg-accent');

/** Klassen aller String-Teile unterhalb eines Knotens, mit Quellzeile. */
function literalTokens(node: ts.Node, file: ts.SourceFile): ClassToken[] {
  if (ts.isStringLiteralLike(node) || ts.isTemplateLiteralToken(node)) {
    const start = file.getLineAndCharacterOfPosition(node.getStart(file)).line + 1;
    return node.text.split('\n').flatMap((text, idx) => parseTokens(text, start + idx));
  }
  return node.getChildren(file).flatMap((child) => literalTokens(child, file));
}

interface Element {
  line: number;
  variant: string[];
  tokens: ClassToken[];
}

/** cva: die Basis allein und zusammen mit jeder Variante (auch compoundVariants). */
function cvaUnits(call: ts.CallExpression, file: ts.SourceFile): ClassToken[][] {
  const [baseNode, config] = call.arguments;
  const base = baseNode ? literalTokens(baseNode, file) : [];
  const values: ts.Node[] = [];
  if (config && ts.isObjectLiteralExpression(config)) {
    for (const entry of config.properties.filter(ts.isPropertyAssignment)) {
      const name = entry.name.getText(file);
      const value = entry.initializer;
      if (name === 'variants' && ts.isObjectLiteralExpression(value)) {
        for (const group of value.properties.filter(ts.isPropertyAssignment)) {
          if (!ts.isObjectLiteralExpression(group.initializer)) continue;
          for (const option of group.initializer.properties.filter(ts.isPropertyAssignment)) {
            values.push(option.initializer);
          }
        }
      }
      if (name === 'compoundVariants' && ts.isArrayLiteralExpression(value)) {
        values.push(...value.elements);
      }
    }
  }
  return [base, ...values.map((value) => [...base, ...literalTokens(value, file)])];
}

/** Zerlegt den Quelltext in Klassen-Ausdrücke (units) und JSX-Elemente. */
function analyse(source: string): { units: ClassToken[][]; elements: Element[] } {
  const file = ts.createSourceFile(
    'probe.tsx',
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );
  const units: ClassToken[][] = [];
  const elements: Element[] = [];
  const visit = (node: ts.Node) => {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      const attributes = node.attributes.properties;
      const attribute = (name: string) =>
        attributes.filter(ts.isJsxAttribute).find((a) => a.name.getText(file) === name);
      const variantNode = attribute('variant');
      const variant = variantNode ? literalTokens(variantNode, file).map(fullName) : [];
      const className = attribute('className');
      const tokens = className ? literalTokens(className, file) : [];
      const line = file.getLineAndCharacterOfPosition(node.getStart(file)).line + 1;
      elements.push({ line, variant, tokens });

      // Die destructive-Variante aus ui/button.tsx bringt ihre Flächen mit.
      const surface =
        node.tagName.getText(file) === 'Button' && variant.includes('destructive')
          ? parseTokens('bg-destructive dark:bg-destructive/60', line)
          : [];
      units.push([...surface, ...tokens]);
      attributes.filter((a) => a !== className).forEach(visit);
      return;
    }
    if (ts.isCallExpression(node)) {
      const callee = node.expression.getText(file);
      if (callee === 'cva') {
        units.push(...cvaUnits(node, file));
        return;
      }
      if (callee === 'cn' || callee === 'clsx') {
        units.push(literalTokens(node, file));
        return;
      }
    }
    if (ts.isStringLiteralLike(node) || ts.isTemplateExpression(node)) {
      units.push(literalTokens(node, file));
      return;
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  return { units, elements };
}

const hasRestingDestructive = (tokens: ClassToken[]) =>
  tokens.some((t) => ['bg-destructive', 'dark:bg-destructive'].includes(fullName(t)));

/**
 * Regel 1: weiße Schrift auf voller destructive-Fläche. dark:text-white ist nur erlaubt, wenn
 * derselbe Ausdruck die Fläche im Dunkelmodus abschwächt (dark:bg-destructive/NN).
 */
function whiteOnDestructive(source: string): number[] {
  const lines = analyse(source).units.flatMap((tokens) => {
    if (!hasRestingDestructive(tokens)) return [];
    const dimmedDark = tokens.some(
      (t) => t.variants.join(':') === 'dark' && /^bg-destructive\/\d+$/.test(t.utility),
    );
    return tokens
      .filter(
        (t) =>
          /^text-white(\/\d+)?$/.test(t.utility) && !(t.variants.includes('dark') && dimmedDark),
      )
      .map((t) => t.line);
  });
  return [...new Set(lines)];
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

/**
 * Regel 4: eigene Hover-Schrift an Knöpfen, deren Variante in ui/button.tsx Hover-Klassen setzt.
 * outline: ohne dark:hover:text gewinnt im Dunkelmodus dark:hover:text-foreground.
 * ghost: die volle Akzentfläche bleibt, dazu passt nur hover:text-accent-foreground.
 */
function buttonHoverText(source: string): number[] {
  const isHoverText = (t: ClassToken) =>
    t.variants.includes('hover') && t.utility.startsWith('text-');
  return analyse(source)
    .elements.filter(({ variant, tokens }) => {
      const hover = tokens.filter(isHoverText);
      const light = hover.filter((t) => !t.variants.includes('dark'));
      const outline =
        variant.includes('outline') && light.length > 0 && light.length === hover.length;
      const ghost =
        variant.includes('ghost') && hover.some((t) => t.utility !== 'text-accent-foreground');
      return outline || ghost;
    })
    .map(({ line }) => line);
}

/** Verstöße aller Dateien als "Datei:Zeile". */
function findings(rule: (source: string) => number[]): string[] {
  return scanned.flatMap(([path, source]) => rule(source).map((line) => `${path}:${line}`));
}

/**
 * Vergleicht die Treffer je Datei mit der Ausnahmeliste. Die Zahl muss genau stimmen: auch eine
 * weggefallene Stelle wird gemeldet, sonst könnte eine neue unbemerkt ihren Platz einnehmen.
 */
function mismatches(hits: [string, number[]][], allowed: Allowed[]): string[] {
  const paths = new Set([...hits.map(([path]) => path), ...allowed.map((a) => a.path)]);
  return [...paths].flatMap((path) => {
    const lines = hits.find(([hit]) => hit === path)?.[1] ?? [];
    const expected = allowed.find((a) => a.path === path)?.count ?? 0;
    if (lines.length === expected) return [];
    if (expected === 0) return lines.map((line) => `${path}:${line}`);
    const note = `(${lines.length} statt ${expected})`;
    return lines.length ? lines.map((line) => `${path}:${line} ${note}`) : [`${path} ${note}`];
  });
}

const hitsByFile = (rule: (source: string) => number[]): [string, number[]][] =>
  scanned.map(([path, source]) => [path, rule(source)]);

describe('Kontrastregeln im Quelltext', () => {
  it('Regel 1: keine weiße Schrift auf voller destructive-Fläche', () => {
    expect(findings(whiteOnDestructive)).toEqual([]);
  });

  it('Regel 2: jede volle Akzent-Hover-Fläche setzt die Akzent-Schrift', () => {
    expect(findings(accentHoverWithoutText)).toEqual([]);
  });

  it('Regel 3: abgeschwächtes Grau nur an den erlaubten Stellen', () => {
    expect(mismatches(hitsByFile(dimmedMutedText), DIMMED_ALLOWED)).toEqual([]);
  });

  it('Regel 4: eigene Hover-Schrift an Outline- und Ghost-Knöpfen', () => {
    expect(mismatches(hitsByFile(buttonHoverText), BUTTON_HOVER_ALLOWED)).toEqual([]);
  });

  it('Reichweite: der Scan sieht die bekannten Flächen und Knöpfe', () => {
    const analysed = scanned.map(([, source]) => analyse(source));
    const accentLines = findings((source) => matchingLines(source, hasSolidAccentHover));
    const destructive = analysed.flatMap((a) => a.units).filter(hasRestingDestructive);
    const outline = analysed
      .flatMap((a) => a.elements)
      .filter((e) => e.variant.includes('outline'));

    expect(accentLines.length).toBeGreaterThanOrEqual(20);
    expect(destructive.length).toBeGreaterThanOrEqual(10);
    expect(outline.length).toBeGreaterThanOrEqual(10);
  });

  it('Selbsttest Regel 1', () => {
    expect(whiteOnDestructive('className="bg-destructive text-white"')).toEqual([1]);
    expect(whiteOnDestructive("a;\n('text-white hover:x bg-destructive');")).toEqual([2]);
    expect(whiteOnDestructive('className="bg-destructive/10 text-white"')).toEqual([]);
    expect(whiteOnDestructive('className="hover:bg-destructive text-white"')).toEqual([]);
  });

  it('Selbsttest Regel 1: mehrzeilige Ausdrücke und Button-Variante', () => {
    expect(
      whiteOnDestructive("const c = cn(\n  'bg-destructive',\n  busy && 'text-white',\n);"),
    ).toEqual([3]);
    expect(whiteOnDestructive('const c = `bg-destructive px-2\n  text-white`;')).toEqual([2]);
    expect(
      whiteOnDestructive('const x = <Button variant="destructive" className="text-white" />;'),
    ).toEqual([1]);
    expect(
      whiteOnDestructive('const x = <Button variant="destructive" className="dark:text-white" />;'),
    ).toEqual([]);
  });

  it('Selbsttest Regel 1: dark:text-white nur auf abgeschwächter Dunkel-Fläche', () => {
    const solid = 'bg-destructive text-destructive-foreground dark:text-white';
    expect(whiteOnDestructive(`const c = '${solid}';`)).toEqual([1]);
    expect(whiteOnDestructive(`const c = '${solid} dark:bg-destructive/60';`)).toEqual([]);
    expect(whiteOnDestructive(`const c = '${solid} dark:hover:bg-destructive/60';`)).toEqual([1]);
    // cva: eine Abschwächung in einer anderen Variante zählt nicht.
    expect(
      whiteOnDestructive(`const v = cva('p-1', {
  variants: {
    variant: {
      destructive: '${solid}',
      other: 'dark:bg-destructive/60',
    },
  },
});`),
    ).toEqual([4]);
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

    expect(buttonHoverText(button(`${arrow}className="hover:text-red-400"`))).toEqual([2]);
    expect(
      buttonHoverText(button(`${arrow}className={cn('w-full', busy && 'hover:text-red-400')}`)),
    ).toEqual([2]);
    expect(
      buttonHoverText(button(`${arrow}className="hover:text-red-400 dark:hover:text-red-400"`)),
    ).toEqual([]);
    expect(buttonHoverText(button(`${arrow}className="text-red-400"`))).toEqual([]);
  });

  it('Selbsttest Regel 4: Ghost-Knöpfe', () => {
    const ghost = (classes: string) =>
      `const x = (\n  <Button variant="ghost" className="${classes}" />\n);`;

    expect(buttonHoverText(ghost('hover:text-red-400'))).toEqual([2]);
    expect(buttonHoverText(ghost('hover:text-foreground'))).toEqual([2]);
    expect(buttonHoverText(ghost('dark:hover:text-foreground'))).toEqual([2]);
    expect(buttonHoverText(ghost('hover:text-accent-foreground dark:hover:text-red-400'))).toEqual([
      2,
    ]);
    expect(buttonHoverText(ghost('hover:text-accent-foreground'))).toEqual([]);
    expect(buttonHoverText(ghost('text-muted-foreground'))).toEqual([]);
  });

  it('Selbsttest Ausnahmen: die Zahl muss genau stimmen', () => {
    const allowed = [{ path: '/a.tsx', count: 2, reason: 'Probe' }];

    expect(mismatches([['/a.tsx', [3, 9]]], allowed)).toEqual([]);
    expect(mismatches([['/a.tsx', [3]]], allowed)).toEqual(['/a.tsx:3 (1 statt 2)']);
    expect(mismatches([['/a.tsx', []]], allowed)).toEqual(['/a.tsx (0 statt 2)']);
    expect(mismatches([], allowed)).toEqual(['/a.tsx (0 statt 2)']);
    expect(mismatches([['/b.tsx', [1]]], [])).toEqual(['/b.tsx:1']);
  });
});

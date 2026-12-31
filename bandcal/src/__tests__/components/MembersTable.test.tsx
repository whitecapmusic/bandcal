import { describe, it, expect, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MembersTable } from '@/components/members/MembersTable';
import { RoleBadge } from '@/components/members/RoleBadge';
import { composite, contrastRatio } from '@/__tests__/helpers/contrast';
import type { Member, MemberFeed } from '@/lib/api';

// UX-02: Jede Taste wirkt nur dort, wo der Fokus steht. Tasten auf den Aktionen
// öffnen die Zeile nicht, und ohne Navigationstaste wandert der Fokus nie.

function member(id: number, name: string, role: Member['role']): Member {
  return {
    id,
    name,
    email: `${name.toLowerCase()}@band.test`,
    role,
    instrument: null,
    tags: null,
    active: 1,
    created_at: '2026-01-01T10:00:00.000Z',
    updated_at: '2026-01-01T10:00:00.000Z',
  };
}

const ANNA = member(1, 'Anna', 'Manager');
const BEN = member(2, 'Ben', 'Musiker');
const CEM = member(3, 'Cem', 'Crew');
const THREE = [ANNA, BEN, CEM];

function setup(members: Member[] = THREE, feeds: Record<number, MemberFeed[]> = {}) {
  const handlers = {
    onSort: vi.fn(),
    onEdit: vi.fn(),
    onToggleActive: vi.fn(),
    onDelete: vi.fn(),
    onRowClick: vi.fn(),
    onRoleFilter: vi.fn(),
    onResetFilters: vi.fn(),
  };
  const ui = (list: Member[]) => (
    <>
      <input aria-label="Suche" />
      <MembersTable
        members={list}
        feedsByMember={feeds}
        sortCol="name"
        sortDir="asc"
        {...handlers}
      />
    </>
  );
  const view = render(ui(members));
  return {
    ...handlers,
    user: userEvent.setup(),
    shorten: (list: Member[]) => view.rerender(ui(list)),
  };
}

function rowOf(m: Member): HTMLTableRowElement {
  const row = screen.getByText(m.email).closest('tr');
  if (!row) throw new Error(`Keine Zeile für ${m.name}`);
  return row;
}

const nameButton = (m: Member) => screen.getByRole('button', { name: `${m.name} öffnen` });

const KEYS = [
  ['Enter', '{Enter}'],
  ['Leertaste', ' '],
] as const;

const OWN_ACTIONS = [
  { label: 'Bearbeiten', button: 'Ben bearbeiten', callback: 'onEdit' },
  { label: 'Deaktivieren', button: 'Ben deaktivieren', callback: 'onToggleActive' },
  { label: 'die Rolle', button: 'Musiker', callback: 'onRoleFilter' },
] as const;

const OWN_ACTION_CASES = OWN_ACTIONS.flatMap((action) =>
  KEYS.map(([keyName, key]) => ({ ...action, keyName, key })),
);

describe('MembersTable: Tasten auf den Aktionen', () => {
  // Bewusst die zweite Zeile: In der ersten stimmt der Index schon, dort fiele
  // ein Fokus-Sprung zur Zeile nicht auf.
  it.each(OWN_ACTION_CASES)(
    '$keyName auf $label löst nur diese Aktion aus',
    async ({ button, callback, key }) => {
      const ctx = setup();
      const target = within(rowOf(BEN)).getByRole('button', { name: button });
      target.focus();

      await ctx.user.keyboard(key);

      expect(ctx[callback]).toHaveBeenCalledTimes(1);
      expect(ctx.onRowClick).not.toHaveBeenCalled();
    },
  );

  it.each(OWN_ACTION_CASES)(
    '$keyName auf $label: der Fokus bleibt auf dem Knopf',
    async ({ button, key }) => {
      const ctx = setup();
      const target = within(rowOf(BEN)).getByRole('button', { name: button });
      target.focus();

      await ctx.user.keyboard(key);

      expect(target).toHaveFocus();
    },
  );

  it('Enter auf Löschen öffnet nur den Dialog', async () => {
    const ctx = setup();
    within(rowOf(BEN)).getByRole('button', { name: 'Ben löschen' }).focus();

    await ctx.user.keyboard('{Enter}');

    expect(await screen.findByRole('alertdialog')).toBeInTheDocument();
    expect(ctx.onRowClick).not.toHaveBeenCalled();
    expect(ctx.onDelete).not.toHaveBeenCalled();
  });
});

describe('MembersTable: Mitglied öffnen', () => {
  it.each(KEYS)('%s auf dem Namen öffnet genau einmal', async (_keyName, key) => {
    const ctx = setup();
    nameButton(BEN).focus();

    await ctx.user.keyboard(key);

    expect(ctx.onRowClick).toHaveBeenCalledTimes(1);
    expect(ctx.onRowClick).toHaveBeenCalledWith(BEN);
  });

  it('ein Mausklick auf die E-Mail-Zelle öffnet genau einmal', async () => {
    const ctx = setup();

    await ctx.user.click(screen.getByText(BEN.email));

    expect(ctx.onRowClick).toHaveBeenCalledTimes(1);
  });

  it('ein Mausklick auf den Namen öffnet genau einmal', async () => {
    const ctx = setup();

    await ctx.user.click(screen.getByText('Ben'));

    expect(ctx.onRowClick).toHaveBeenCalledTimes(1);
  });

  it('ein Mausklick auf das Rollen-Badge filtert genau einmal und öffnet nicht', async () => {
    const ctx = setup();

    await ctx.user.click(within(rowOf(BEN)).getByRole('button', { name: 'Musiker' }));

    expect(ctx.onRoleFilter).toHaveBeenCalledTimes(1);
    expect(ctx.onRoleFilter).toHaveBeenCalledWith('Musiker');
    expect(ctx.onRowClick).not.toHaveBeenCalled();
  });

  it('ein Mausklick in die Rollen-Zelle neben das Badge öffnet und filtert nicht', async () => {
    const ctx = setup();
    const cell = within(rowOf(BEN)).getByRole('button', { name: 'Musiker' }).closest('td');

    await ctx.user.click(cell!);

    expect(ctx.onRowClick).toHaveBeenCalledTimes(1);
    expect(ctx.onRoleFilter).not.toHaveBeenCalled();
  });
});

describe('MembersTable: Navigation und Fokus', () => {
  it.each([
    ['Pfeil runter', '{ArrowDown}', ANNA, BEN],
    ['Pfeil hoch', '{ArrowUp}', CEM, BEN],
    ['Pos1', '{Home}', CEM, ANNA],
    ['Ende', '{End}', ANNA, CEM],
    ['Pfeil hoch am oberen Rand', '{ArrowUp}', ANNA, ANNA],
    ['Pfeil runter am unteren Rand', '{ArrowDown}', CEM, CEM],
  ])('%s geht von Name zu Name', async (_label, key, from, to) => {
    const ctx = setup();
    nameButton(from).focus();

    await ctx.user.keyboard(key);

    expect(nameButton(to)).toHaveFocus();
    expect(nameButton(to)).toHaveAttribute('tabindex', '0');
  });

  it('Pfeil runter auf „Bearbeiten“ bewegt nichts', async () => {
    const ctx = setup();
    const edit = screen.getByRole('button', { name: 'Ben bearbeiten' });
    edit.focus();

    await ctx.user.keyboard('{ArrowDown}');

    expect(edit).toHaveFocus();
  });

  it('genau ein Name hat tabIndex 0, auch nach dem Kürzen der Liste', async () => {
    const ctx = setup();
    const tabbable = () =>
      screen
        .getAllByRole('button', { name: /öffnen$/ })
        .filter((el) => el.getAttribute('tabindex') === '0');
    expect(tabbable()).toEqual([nameButton(ANNA)]);

    nameButton(ANNA).focus();
    await ctx.user.keyboard('{End}');
    expect(tabbable()).toEqual([nameButton(CEM)]);

    ctx.shorten([ANNA]);
    expect(tabbable()).toEqual([nameButton(ANNA)]);
  });

  it('beim Aufbau nimmt die Tabelle den Fokus nicht', () => {
    setup();

    expect(document.body).toHaveFocus();
  });

  it('beim Kürzen der Liste bleibt der Fokus im Suchfeld', async () => {
    const ctx = setup();
    nameButton(ANNA).focus();
    await ctx.user.keyboard('{End}');
    const search = screen.getByRole('textbox', { name: 'Suche' });
    await ctx.user.click(search);

    ctx.shorten([ANNA]);

    expect(search).toHaveFocus();
  });

  it('die Zeile ist eine normale Tabellenzeile ohne aria-label', () => {
    setup();
    const row = rowOf(BEN);

    expect(screen.getAllByRole('row')).toContain(row);
    expect(row).not.toHaveAttribute('role');
    expect(row).not.toHaveAttribute('aria-label');
    expect(row).not.toHaveAttribute('tabindex');
  });
});

function feed(id: number, enabled: number, lastError: string | null = null): MemberFeed {
  return {
    id,
    member_id: BEN.id,
    url: `https://feed.test/${id}.ics`,
    label: `Feed ${id}`,
    enabled,
    last_synced_at: null,
    event_count: null,
    last_error: lastError,
    filter_mode: 'all',
    empty_kept_blockers: null,
  };
}

const HEALTHY = feed(1, 1);
const BROKEN = feed(2, 1, 'HTTP 404');
const DISABLED = feed(3, 0, 'alter Fehler');
const FEED_TEXTS = ['Feed aktiv', 'Feed-Fehler', 'Kein Feed'] as const;

/** Text und Icon-Form der Namenszelle für die Feeds von Ben. */
function feedState(feeds: MemberFeed[]) {
  const view = render(
    <MembersTable
      members={[BEN]}
      feedsByMember={{ [BEN.id]: feeds }}
      sortCol="name"
      sortDir="asc"
      onSort={() => {}}
      onEdit={() => {}}
      onToggleActive={() => {}}
      onDelete={() => {}}
      onRowClick={() => {}}
      onRoleFilter={() => {}}
      onResetFilters={() => {}}
    />,
  );
  const name = nameButton(BEN);
  const cell = within(name.closest('td')!);
  const texts = FEED_TEXTS.filter((text) => cell.queryByText(text) !== null);
  const icon = name.closest('td')!.querySelector('svg')!;
  const state = {
    texts,
    shape: icon.innerHTML,
    iconClass: icon.getAttribute('class') ?? '',
    hidden: icon.getAttribute('aria-hidden'),
    title: texts.length === 1 ? cell.getByText(texts[0]).parentElement?.title : undefined,
    insideName: texts.some((text) => within(name).queryByText(text) !== null),
  };
  view.unmount();
  return state;
}

describe('MembersTable: Feed-Stand ohne Farbe erkennbar', () => {
  it.each([
    ['ein gesunder Feed', [HEALTHY], 'Feed aktiv'],
    ['ein fehlerhafter Feed', [BROKEN], 'Feed-Fehler'],
    ['kein Feed', [], 'Kein Feed'],
    ['nur abgeschaltete Feeds', [DISABLED], 'Kein Feed'],
    ['fehlerhaft vor gesund', [BROKEN, HEALTHY], 'Feed-Fehler'],
    ['gesund vor fehlerhaft', [HEALTHY, BROKEN], 'Feed-Fehler'],
  ])('%s', (_label, feeds, expected) => {
    const state = feedState(feeds);

    expect(state.texts).toEqual([expected]);
    expect(state.title).toBe(expected);
    expect(state.hidden).toBe('true');
    expect(state.insideName).toBe(false);
  });

  it('jeder Zustand hat eine eigene Icon-Form', () => {
    const shapes = [[HEALTHY], [BROKEN], []].map((feeds) => feedState(feeds).shape);

    expect(new Set(shapes).size).toBe(3);
  });

  it('das Icon für „Kein Feed“ ist nicht abgeschwächt', () => {
    const { iconClass } = feedState([]);

    expect(iconClass).toContain('text-muted-foreground');
    expect(iconClass).not.toContain('text-muted-foreground/');
  });
});

// Tailwind-Farben aus `tailwindcss/theme.css` (oklch), nach sRGB umgerechnet.
const PALETTE: Record<string, string> = {
  'blue-400': '#51a2ff',
  'blue-500': '#2b7fff',
  'blue-700': '#1447e6',
  'purple-400': '#c27aff',
  'purple-500': '#ad46ff',
  'purple-700': '#8200db',
  'gray-400': '#99a1af',
  'gray-500': '#6a7282',
  'gray-700': '#364153',
};

const CSS = readFileSync(path.resolve(__dirname, '../../index.css'), 'utf8');

function token(selector: ':root' | '.dark', name: string): string {
  const block = new RegExp(`^\\${selector} \\{([^}]*)\\}`, 'm').exec(CSS)?.[1];
  const value = new RegExp(`--${name}:\\s*(#[0-9a-f]+);`, 'i').exec(block ?? '')?.[1];
  if (!value) throw new Error(`Token --${name} in ${selector} nicht gefunden`);
  return value;
}

function paletteColor(classes: string[], pattern: RegExp): string | undefined {
  const match = classes.map((cls) => pattern.exec(cls)).find(Boolean);
  if (!match) return undefined;
  const hex = PALETTE[match[1]];
  if (!hex) throw new Error(`Farbe ${match[1]} fehlt in der Tabelle`);
  return hex;
}

describe('RoleBadge: Kontrast der Schrift', () => {
  const ROLE_CASES = ['Manager', 'Musiker', 'Crew', 'Tontechnik'].flatMap((role) => [
    { role, mode: 'hell', selector: ':root' as const },
    { role, mode: 'dunkel', selector: '.dark' as const },
  ]);

  it.each(ROLE_CASES)('$role, $mode: mindestens 4,5:1', ({ role, selector }) => {
    render(<RoleBadge role={role} />);
    const classes = screen.getByText(role).className.split(/\s+/);
    const light = paletteColor(classes, /^text-([a-z]+-\d+)$/);
    const dark = paletteColor(classes, /^dark:text-([a-z]+-\d+)$/);
    const text = selector === '.dark' ? (dark ?? light) : light;
    const tone = paletteColor(classes, /^bg-([a-z]+-\d+)\/20$/);

    const card = token(selector, 'card');
    const hoveredRow = composite(token(selector, 'muted'), 0.5, token(selector, 'background'));
    for (const surface of [card, hoveredRow]) {
      expect(contrastRatio(text!, composite(tone!, 0.2, surface))).toBeGreaterThanOrEqual(4.5);
    }
  });

  it('beim Überfahren erscheint ein Ring, die Schrift wird nicht abgeschwächt', () => {
    // `role` ist hier eine Prop der Komponente, ein Literal hielte die a11y-Regel für ARIA.
    const crew = 'Crew';
    render(<RoleBadge role={crew} onClick={() => {}} />);
    const badge = screen.getByRole('button', { name: 'Crew' });

    expect(badge.className).not.toMatch(/(^|[\s:])opacity-/);
    expect(badge).toHaveClass('hover:ring-1', 'hover:ring-current');
  });
});

describe('MembersTable: Leerhinweis', () => {
  it('leere Liste heißt „gefiltert“: Text ohne Abschwächung und „Filter zurücksetzen“', async () => {
    const { user, onResetFilters } = setup([]);

    expect(screen.getByText('Keine Mitglieder für diese Filter').className).not.toMatch(
      /(^|[\s:])opacity-/,
    );
    await user.click(screen.getByRole('button', { name: 'Filter zurücksetzen' }));
    expect(onResetFilters).toHaveBeenCalledTimes(1);
  });
});

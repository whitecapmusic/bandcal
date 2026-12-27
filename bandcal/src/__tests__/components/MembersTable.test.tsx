import { describe, it, expect, vi } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MembersTable } from '@/components/members/MembersTable';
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

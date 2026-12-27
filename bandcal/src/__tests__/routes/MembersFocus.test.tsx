import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import Members from '@/routes/Members';
import type { Member } from '@/lib/api';

// UX-02 / D-22: Nach jedem Dialog und nach dem Löschen steht der Fokus an einer
// sinnvollen Stelle der Seite, nie auf body. Echte Tabelle, echter Dialog.

const mockListMembers = vi.fn();
const mockListMemberFeeds = vi.fn();
const mockDeleteMember = vi.fn();

vi.mock('sonner', () => ({ toast: { error: vi.fn(), success: vi.fn(), custom: vi.fn() } }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listMembers: (...args: unknown[]) => mockListMembers(...args) as Promise<unknown>,
      listMemberFeeds: (...args: unknown[]) => mockListMemberFeeds(...args) as Promise<unknown>,
      deleteMember: (...args: unknown[]) => mockDeleteMember(...args) as Promise<unknown>,
    },
  };
});
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false }),
}));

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

let store: Member[] = [];

beforeEach(() => {
  vi.clearAllMocks();
  store = [ANNA, BEN, CEM];
  mockListMembers.mockImplementation(() => Promise.resolve([...store]));
  mockListMemberFeeds.mockResolvedValue([]);
  mockDeleteMember.mockImplementation((id: number) => {
    store = store.filter((m) => m.id !== id);
    return Promise.resolve();
  });
});

const button = (name: string) => screen.getByRole('button', { name });
const addButton = () => button('Mitglied hinzufügen');

async function renderPage() {
  render(<Members />);
  await screen.findByRole('button', { name: `${store[0].name} öffnen` });
  return userEvent.setup();
}

type User = ReturnType<typeof userEvent.setup>;

async function press(user: User, name: string) {
  button(name).focus();
  await user.keyboard('{Enter}');
}

async function confirmDelete(user: User, name: string) {
  await press(user, `${name} löschen`);
  const dialog = await screen.findByRole('alertdialog');
  await user.click(within(dialog).getByRole('button', { name: 'Löschen' }));
  await waitFor(() => {
    expect(screen.queryByRole('button', { name: `${name} öffnen` })).not.toBeInTheDocument();
  });
}

describe('Members: Fokus nach dem Löschdialog', () => {
  it('Abbrechen: zurück auf den Löschen-Knopf', async () => {
    const user = await renderPage();
    await press(user, 'Ben löschen');
    const dialog = await screen.findByRole('alertdialog');

    await user.click(within(dialog).getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(button('Ben löschen')).toHaveFocus());
    expect(mockDeleteMember).not.toHaveBeenCalled();
  });

  it('mittlere Zeile gelöscht: auf den Namen der folgenden Zeile', async () => {
    const user = await renderPage();

    await confirmDelete(user, 'Ben');

    await waitFor(() => expect(button('Cem öffnen')).toHaveFocus());
    expect(button('Cem öffnen')).toHaveAttribute('tabindex', '0');
  });

  it('letzte Zeile gelöscht: auf den Namen der vorigen Zeile', async () => {
    const user = await renderPage();

    await confirmDelete(user, 'Cem');

    await waitFor(() => expect(button('Ben öffnen')).toHaveFocus());
  });

  it('einziges Mitglied gelöscht: auf „Mitglied hinzufügen“', async () => {
    store = [BEN];
    const user = await renderPage();

    await confirmDelete(user, 'Ben');

    await waitFor(() => expect(addButton()).toHaveFocus());
  });

  // So läuft es in der App: Der Dialog ist längst zu, wenn die Zeile verschwindet.
  it('langsames Löschen: erst auf dem Löschen-Knopf, dann auf der folgenden Zeile', async () => {
    let finish = () => {};
    mockDeleteMember.mockImplementation(
      (id: number) =>
        new Promise<void>((resolve) => {
          finish = () => {
            store = store.filter((m) => m.id !== id);
            resolve();
          };
        }),
    );
    const user = await renderPage();
    await press(user, 'Ben löschen');
    const dialog = await screen.findByRole('alertdialog');
    await user.click(within(dialog).getByRole('button', { name: 'Löschen' }));
    await waitFor(() => expect(button('Ben löschen')).toHaveFocus());

    finish();

    await waitFor(() => expect(button('Cem öffnen')).toHaveFocus());
  });

  it('Löschen schlägt fehl: der Fokus bleibt auf dem Löschen-Knopf', async () => {
    mockDeleteMember.mockRejectedValue('gesperrt');
    const user = await renderPage();
    await press(user, 'Ben löschen');
    const dialog = await screen.findByRole('alertdialog');

    await user.click(within(dialog).getByRole('button', { name: 'Löschen' }));

    await waitFor(() => expect(mockDeleteMember).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(button('Ben löschen')).toHaveFocus());
    // Auch nach den zwei Frames der Nachbar-Prüfung noch dort.
    await new Promise((resolve) => setTimeout(resolve, 80));
    expect(button('Ben löschen')).toHaveFocus();
  });
});

describe('Members: Fokus nach dem Mitglied-Dialog', () => {
  it('Bearbeiten, Esc: zurück auf „Ben bearbeiten“', async () => {
    const user = await renderPage();
    await press(user, 'Ben bearbeiten');
    await screen.findByRole('dialog');

    await user.keyboard('{Escape}');

    await waitFor(() => expect(button('Ben bearbeiten')).toHaveFocus());
  });

  it('„Mitglied hinzufügen“, Esc: zurück dorthin', async () => {
    const user = await renderPage();
    await press(user, 'Mitglied hinzufügen');
    await screen.findByRole('dialog');

    await user.keyboard('{Escape}');

    await waitFor(() => expect(addButton()).toHaveFocus());
  });

  it('geändert, Esc, „Verwerfen“: zurück auf „Ben bearbeiten“', async () => {
    const user = await renderPage();
    await press(user, 'Ben bearbeiten');
    const modal = await screen.findByRole('dialog');
    await user.type(within(modal).getByLabelText(/^Name/), 'x');
    await user.keyboard('{Escape}');
    const discard = await screen.findByRole('alertdialog');

    await user.click(within(discard).getByRole('button', { name: 'Verwerfen' }));

    await waitFor(() => expect(button('Ben bearbeiten')).toHaveFocus());
  });

  it('geändert, Esc, „Abbrechen“: der Fokus bleibt im Mitglied-Dialog', async () => {
    const user = await renderPage();
    await press(user, 'Ben bearbeiten');
    const modal = await screen.findByRole('dialog');
    const nameField = within(modal).getByLabelText(/^Name/);
    await user.type(nameField, 'x');
    await user.keyboard('{Escape}');
    const discard = await screen.findByRole('alertdialog');

    await user.click(within(discard).getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    await new Promise((resolve) => setTimeout(resolve, 80));
    expect(screen.getByRole('dialog').contains(document.activeElement)).toBe(true);
  });

  it('aus dem Detail-Panel, Esc: auf „Mitglied hinzufügen“', async () => {
    const user = await renderPage();
    await press(user, 'Ben öffnen');
    const panel = await screen.findByRole('complementary', { name: 'Mitglied-Details' });
    await user.click(within(panel).getByRole('button', { name: 'Bearbeiten' }));
    await screen.findByRole('dialog');

    await user.keyboard('{Escape}');

    await waitFor(() => expect(addButton()).toHaveFocus());
  });
});

describe('MemberModal: Rollenwahl ohne Farbe erkennbar', () => {
  const ROLES = ['Manager', 'Musiker', 'Crew'];

  async function openRoleGroup() {
    const user = await renderPage();
    await press(user, 'Ben bearbeiten');
    const modal = await screen.findByRole('dialog');
    const group = within(modal).getByRole('group', { name: /^Rolle/ });
    const role = (name: string) => within(group).getByRole('button', { name });
    return { user, role };
  }

  function expectSelected(role: (name: string) => HTMLElement, selected: string) {
    for (const name of ROLES) {
      const isSelected = name === selected;
      expect(role(name)).toHaveAttribute('aria-pressed', String(isSelected));
      expect(role(name).querySelectorAll('svg')).toHaveLength(isSelected ? 1 : 0);
    }
  }

  it('nur die gewählte Rolle trägt den Haken, keine ist abgeschwächt', async () => {
    const { role } = await openRoleGroup();

    expectSelected(role, 'Musiker');
    for (const name of ROLES) {
      for (const element of [role(name), within(role(name)).getByText(name)]) {
        expect(element.className).not.toMatch(/(^|[\s:])opacity-/);
      }
    }
  });

  it('beim Wählen wandern Haken und aria-pressed mit', async () => {
    const { user, role } = await openRoleGroup();

    await user.click(role('Crew'));

    expectSelected(role, 'Crew');
  });
});

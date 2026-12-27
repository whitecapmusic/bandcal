/**
 * D-21 an der Seite: Die Filter der Liste rechts machen in Matrix und Kalender
 * niemanden scheinbar frei. Die Balken werden ueber `title` gesucht, die Listenzeilen
 * ueber ihren Text (die Balken haben keinen Textinhalt).
 */
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import Sperrtermine from '@/routes/Sperrtermine';
import type { Blocker, Member } from '@/lib/api';

const NOW = '2026-06-15T12:00:00.000Z';

const backend = vi.hoisted(() => ({ blockers: [] as Blocker[] }));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  const member = (id: number, name: string): Member => ({
    id,
    name,
    email: `${name.toLowerCase()}@test.local`,
    role: 'Musiker',
    instrument: null,
    tags: '[]',
    active: 1,
    created_at: '2026-01-01T00:00:00.000Z',
    updated_at: '2026-01-01T00:00:00.000Z',
  });
  return {
    ...original,
    api: {
      ...original.api,
      // Filtert wie list_blockers im Backend: nach Mitglied und nach end_at.
      listBlockers: (memberId?: number, includePast?: boolean) =>
        Promise.resolve(
          backend.blockers.filter(
            (b) =>
              (memberId === undefined || b.member_id === memberId) &&
              (includePast || b.end_at >= NOW),
          ),
        ),
      listMembers: () => Promise.resolve([member(1, 'Anna'), member(2, 'Ben')]),
      listEvents: () => Promise.resolve([]),
    },
  };
});

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ triggerFullSync: vi.fn(() => Promise.resolve()) }),
}));

function blocker(id: number, memberId: number, day: string, title: string): Blocker {
  return {
    id,
    member_id: memberId,
    start_at: `${day}T00:00:00.000Z`,
    end_at: `${day}T23:59:59.000Z`,
    title,
    note: null,
    manager_notes: null,
    all_day: 1,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2026-01-01T00:00:00.000Z',
    deletable: 1,
  };
}

const ANNA = blocker(1, 1, '2026-06-20', 'Zahnarzt');
const BEN = blocker(2, 2, '2026-06-22', 'Urlaub');
const BEN_PAST = blocker(3, 2, '2026-06-03', 'Messe');

beforeAll(() => {
  // react-resizable-panels braucht ResizeObserver, den jsdom nicht liefert.
  if (typeof globalThis.ResizeObserver === 'undefined') {
    globalThis.ResizeObserver = class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
  }
});

beforeEach(() => {
  // Nur Date einfrieren, Timer bleiben echt.
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-06-15T12:00:00'));
});

afterEach(() => {
  vi.useRealTimers();
});

function renderPage() {
  render(
    <MemoryRouter>
      <Sperrtermine />
    </MemoryRouter>,
  );
}

/** Laedt Anna und Ben und filtert die Liste rechts auf Anna. */
async function renderFilteredToAnna() {
  backend.blockers = [ANNA, BEN];
  const user = userEvent.setup();
  renderPage();
  await screen.findByText('Urlaub');
  await user.selectOptions(screen.getByLabelText('Mitglied filtern'), '1');
  await waitFor(() => expect(screen.queryByText('Urlaub')).toBeNull());
  expect(screen.getByText('Zahnarzt')).toBeInTheDocument();
  return user;
}

describe('Sperrtermine: Filter der Liste und Ansichten (D-21)', () => {
  it('calendar keeps the blockers of members filtered out of the list', async () => {
    await renderFilteredToAnna();

    expect(screen.getAllByTitle('Urlaub')).toHaveLength(1);
    expect(screen.getAllByTitle('Zahnarzt')).toHaveLength(1);
  });

  it('matrix keeps the blockers of members filtered out of the list', async () => {
    const user = await renderFilteredToAnna();

    await user.click(screen.getByRole('button', { name: 'Matrix' }));

    expect(screen.getAllByTitle('Urlaub')).toHaveLength(1);
    expect(screen.getAllByTitle('Zahnarzt')).toHaveLength(1);
  });

  it('shows past blockers in the calendar instead of the empty state', async () => {
    backend.blockers = [BEN_PAST];
    renderPage();

    expect(await screen.findAllByTitle('Messe')).toHaveLength(1);
    expect(screen.queryByText(/Noch keine Sperrtermine/)).toBeNull();
    expect(screen.getByText('Keine Sperrtermine gefunden.')).toBeInTheDocument();
    expect(screen.queryByText('Messe')).toBeNull();
  });

  it('shows the empty state without any blocker', async () => {
    backend.blockers = [];
    renderPage();

    expect(await screen.findByText(/Noch keine Sperrtermine/)).toBeInTheDocument();
  });
});

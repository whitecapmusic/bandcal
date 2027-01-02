import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { format } from 'date-fns';
import Events from '@/routes/Events';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent } from '@/lib/api';
import { resetPendingDeletesForTests } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { settleFrames } from '@/test/settleFrames';

// D-16: Wer den Termin-Dialog per Tastatur bedient, verliert beim Schließen nie seine Stelle.
// Geprüft wird an der echten Terminseite, immer auf das konkrete Ziel.

const mockListEvents = vi.fn();
const mockUpdateEvent = vi.fn();
const mockSendStatus = vi.fn();

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false, caldavSyncError: null }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    dismiss: vi.fn(),
  }),
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
  SettingsProvider: ({ children }: { children: React.ReactNode }) => children,
}));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listEvents: () => mockListEvents() as Promise<unknown>,
      listBlockers: () => Promise.resolve([]),
      listMembers: () => Promise.resolve([mockMember]),
      getEventMembersBatch: () => Promise.resolve({ '1': [1] }),
      getEventMembers: () => Promise.resolve([1]),
      getConflictsForEvents: () => Promise.resolve([]),
      checkConflicts: () => Promise.resolve([]),
      checkSendConflicts: () => Promise.resolve([]),
      getSendStatusesBatch: () => Promise.resolve({}),
      getEventSendStatus: () => mockSendStatus() as Promise<unknown>,
      getSettings: () => Promise.resolve(mockSettings),
      getDbPath: () => Promise.resolve({ path: 'C:/probe.sqlite' }),
      updateEvent: () => mockUpdateEvent() as Promise<unknown>,
      deleteEvent: () => Promise.resolve(),
      updateEventStatus: () => Promise.resolve(),
    },
  };
});

const NEVER_SENT = {
  last_sent_at: null,
  has_pending_update: false,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
  method: null,
  recipients: [],
};

/** Termin am `day` des laufenden Monats: im Monatsraster sicher sichtbar. */
function thisMonth(day: number, patch: Partial<BandEvent> = {}): BandEvent {
  const prefix = `${format(new Date(), 'yyyy-MM')}-${String(day).padStart(2, '0')}`;
  return {
    ...FEST,
    start_at: `${prefix}T18:00:00.000Z`,
    end_at: `${prefix}T20:00:00.000Z`,
    ...patch,
  };
}

// Liste (Standard: ohne Vergangene) zeigt nur Zukünftiges.
const FEST: BandEvent = {
  ...mockEvent,
  id: 1,
  title: 'Sommerfest',
  event_type: 'Gig',
  status: 'CONFIRMED',
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};
const PAST: BandEvent = {
  ...FEST,
  start_at: '2001-06-01T18:00:00.000Z',
  end_at: '2001-06-01T22:00:00.000Z',
};

function mount({ view, entry = '/' }: { view?: 'calendar'; entry?: string } = {}) {
  const user = userEvent.setup();
  render(
    <MemoryRouter initialEntries={[entry]}>
      <Events defaultView={view} />
    </MemoryRouter>,
  );
  return user;
}

type User = ReturnType<typeof userEvent.setup>;

const newEventButton = () => screen.getByRole('button', { name: 'Neuer Termin' });
const row = () => document.querySelector<HTMLElement>('[data-list-event-id="1"]')!;
const bar = () => document.querySelector<HTMLElement>('[data-event-id="1"]')!;
const editDialog = () => screen.getByRole('dialog', { name: 'Termin bearbeiten' });
const inEdit = (name: string | RegExp) => within(editDialog()).getByRole('button', { name });
const noDialog = () => {
  expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
};

async function dialogReady() {
  const dialog = await screen.findByRole('dialog', { name: 'Termin bearbeiten' });
  await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
  await settleFrames();
}

async function openFromRow(user: User) {
  await screen.findByText('Sommerfest');
  row().focus();
  await user.keyboard('{Enter}');
  await dialogReady();
}

async function openPopup(user: User) {
  await screen.findByTitle('Sommerfest');
  bar().focus();
  await user.keyboard('{Enter}');
  return await screen.findByRole('dialog');
}

async function openFromPopup(user: User) {
  const popup = await openPopup(user);
  await user.click(within(popup).getByRole('button', { name: 'Bearbeiten' }));
  await dialogReady();
}

/**
 * Klickt `name`, während `update_event` hängt. Chromium nimmt dem dabei gesperrten Knopf den
 * Fokus, jsdom nicht: das übernimmt `blur()`.
 */
async function clickAndLoseFocus(user: User, name: string) {
  let finish!: () => void;
  mockUpdateEvent.mockReturnValue(
    new Promise(
      (resolve) => (finish = () => resolve({ kind: 'saved', sequence: 1, skippedMemberIds: [] })),
    ),
  );
  const button = inEdit(name);
  await user.click(button);
  expect(button).toBeDisabled();
  // jsdom ignoriert `blur()` auf gesperrten Knöpfen.
  button.removeAttribute('disabled');
  act(() => button.blur());
  button.setAttribute('disabled', '');
  expect(document.body).toHaveFocus();
  await act(async () => {
    finish();
    await Promise.resolve();
  });
}

/** Das nächste Neuladen antwortet erst auf Zuruf. */
function holdReload() {
  let answer!: (list: BandEvent[]) => void;
  mockListEvents.mockReturnValue(new Promise((resolve) => (answer = resolve)));
  return async (list: BandEvent[]) => {
    await act(async () => {
      answer(list);
      await Promise.resolve();
    });
    await settleFrames();
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  localStorage.clear();
  mockListEvents.mockResolvedValue([FEST]);
  mockUpdateEvent.mockResolvedValue({ kind: 'saved', sequence: 1, skippedMemberIds: [] });
  mockSendStatus.mockResolvedValue(NEVER_SENT);
});

describe('Termin-Dialog: Fokus zurück auf die Zeile', () => {
  it('nach Esc', async () => {
    const user = mount();
    await openFromRow(user);

    await user.keyboard('{Escape}');
    await settleFrames();

    noDialog();
    expect(row()).toHaveFocus();
  });

  it('nach „Abbrechen“', async () => {
    const user = mount();
    await openFromRow(user);

    await user.click(inEdit('Abbrechen'));
    await settleFrames();

    noDialog();
    expect(row()).toHaveFocus();
  });

  it('nach Speichern mit unverändertem Datum', async () => {
    const user = mount();
    await openFromRow(user);

    await clickAndLoseFocus(user, 'Speichern');
    await settleFrames();

    noDialog();
    expect(row()).toHaveFocus();
  });
});

// „Vorher“: die Antwort liegt schon bereit, wenn der Dialog den Fokus zurückgibt.
// „Nachher“: sie kommt erst, wenn der Fokus schon auf dem alten Element liegt.
describe.each(['vorher', 'nachher'] as const)(
  'Speichern, Neuladen antwortet %s',
  (order: 'vorher' | 'nachher') => {
    async function saveWithNewList(user: User, list: BandEvent[], old: () => HTMLElement) {
      if (order === 'vorher') {
        mockListEvents.mockResolvedValue(list);
        await clickAndLoseFocus(user, 'Speichern');
        await settleFrames();
      } else {
        const answer = holdReload();
        await clickAndLoseFocus(user, 'Speichern');
        await settleFrames();
        expect(old()).toHaveFocus();
        await answer(list);
      }
      noDialog();
    }

    it('Kalender, anderer Tag: Fokus auf dem Balken am neuen Tag', async () => {
      mockListEvents.mockResolvedValue([thisMonth(10)]);
      const user = mount({ view: 'calendar' });
      await openFromPopup(user);
      const oldBar = bar();

      await saveWithNewList(user, [thisMonth(20)], () => oldBar);

      expect(oldBar).not.toBeInTheDocument();
      expect(bar()).toHaveFocus();
    });

    it('Liste, Datum in der Vergangenheit: Fokus auf „Neuer Termin“', async () => {
      const user = mount();
      await openFromRow(user);
      const oldRow = row();

      await saveWithNewList(user, [PAST], () => oldRow);

      expect(oldRow).not.toBeInTheDocument();
      expect(newEventButton()).toHaveFocus();
    });
  },
);

describe('Neuladen nach Speichern nimmt niemandem den Fokus weg', () => {
  it('liegt er auf einem sichtbaren Element, springt nichts', async () => {
    const user = mount();
    await openFromRow(user);
    const answer = holdReload();
    await clickAndLoseFocus(user, 'Speichern');
    await settleFrames();

    const chip = screen.getByRole('button', { name: 'Vergangene anzeigen' });
    chip.focus();
    await answer([FEST]);

    expect(chip).toHaveFocus();
  });

  it('ist noch ein Dialog offen, greift es nicht hinter ihn', async () => {
    const user = mount();
    await openFromRow(user);
    mockUpdateEvent.mockResolvedValue({ kind: 'gone' });
    const answer = holdReload();
    await user.click(inEdit('Speichern'));
    const spy = vi.spyOn(row(), 'focus');
    act(() => (document.activeElement as HTMLElement).blur());

    await answer([FEST]);

    expect(editDialog()).toBeInTheDocument();
    expect(spy).not.toHaveBeenCalled();
  });
});

describe('Termin-Dialog: Ersatzziele', () => {
  async function deleteEvent(user: User) {
    await user.click(inEdit('Termin löschen'));
    const confirm = await screen.findByRole('alertdialog');
    const confirmDelete = within(confirm).getByRole('button', { name: 'Löschen' });
    await waitFor(() => expect(confirmDelete).toBeEnabled());
    await user.click(confirmDelete);
    await waitFor(noDialog);
    await settleFrames();
  }

  it('Termin gelöscht: „Neuer Termin“', async () => {
    const user = mount();
    await openFromRow(user);

    await deleteEvent(user);

    expect(screen.queryByText('Sommerfest')).not.toBeInTheDocument();
    expect(newEventButton()).toHaveFocus();
  });

  it('aus dem Kalender-Popup: der Balken des Termins', async () => {
    mockListEvents.mockResolvedValue([thisMonth(10)]);
    const user = mount({ view: 'calendar' });
    await openFromPopup(user);

    await user.keyboard('{Escape}');
    await settleFrames();

    noDialog();
    expect(bar()).toHaveFocus();
  });

  it('aus dem Kalender-Popup gelöscht: „Neuer Termin“', async () => {
    mockListEvents.mockResolvedValue([thisMonth(10)]);
    const user = mount({ view: 'calendar' });
    await openFromPopup(user);

    await deleteEvent(user);

    expect(newEventButton()).toHaveFocus();
  });

  it('mit Strg+N geöffnet: nach Esc „Neuer Termin“', async () => {
    const user = mount({ entry: '/?new=true' });
    const dialog = await screen.findByRole('dialog', { name: 'Neuer Termin' });
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    await screen.findByText('Sommerfest');

    await user.keyboard('{Escape}');
    await settleFrames();

    noDialog();
    expect(newEventButton()).toHaveFocus();
  });
});

describe('Rückfragen: Fokus zurück in den Termin-Dialog', () => {
  async function closeWith(user: User, name: string) {
    const layer = await screen.findByRole('alertdialog');
    await user.click(within(layer).getByRole('button', { name }));
    await settleFrames();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  }

  it('Löschrückfrage', async () => {
    const user = mount();
    await openFromRow(user);
    await user.click(inEdit('Termin löschen'));

    await closeWith(user, 'Abbrechen');

    expect(inEdit('Termin löschen')).toHaveFocus();
  });

  it('Sendedialog', async () => {
    const user = mount();
    await openFromRow(user);
    await user.click(inEdit('Einladung senden'));

    await closeWith(user, 'Abbrechen');

    expect(inEdit('Einladung senden')).toHaveFocus();
  });

  it('Absagedialog', async () => {
    mockListEvents.mockResolvedValue([{ ...FEST, status: 'CANCELLED' }]);
    const user = mount();
    await openFromRow(user);
    await user.click(inEdit('Absage senden'));

    await closeWith(user, 'Jetzt nicht');

    expect(inEdit('Absage senden')).toHaveFocus();
  });

  it('„Speichern und senden“: nach „Abbrechen“ auf dem Sende-Knopf', async () => {
    const user = mount();
    await openFromRow(user);
    await user.type(screen.getByLabelText(/^Titel/), ' neu');
    mockListEvents.mockResolvedValue([{ ...FEST, title: 'Sommerfest neu' }]);

    await clickAndLoseFocus(user, 'Speichern und senden');
    await closeWith(user, 'Abbrechen');

    expect(inEdit('Einladung senden')).toHaveFocus();
  });
});

describe('Sende- und Absagedialog aus dem Kalender-Popup', () => {
  async function openLayer(user: User, name: string) {
    const popup = await openPopup(user);
    await user.click(within(popup).getByRole('button', { name }));
    const layer = await screen.findByRole('alertdialog');
    await settleFrames();
    return layer;
  }

  async function close(user: User, layer: HTMLElement, name: string) {
    await user.click(within(layer).getByRole('button', { name }));
    await settleFrames();
    noDialog();
  }

  it('Sendedialog: Fokus auf dem Balken', async () => {
    mockListEvents.mockResolvedValue([thisMonth(10)]);
    const user = mount({ view: 'calendar' });
    const layer = await openLayer(user, 'Senden');

    await close(user, layer, 'Abbrechen');

    expect(bar()).toHaveFocus();
  });

  it('Absagedialog: Fokus auf dem Balken', async () => {
    mockListEvents.mockResolvedValue([thisMonth(10, { status: 'CANCELLED' })]);
    const user = mount({ view: 'calendar' });
    const layer = await openLayer(user, 'Absage');

    await close(user, layer, 'Jetzt nicht');

    expect(bar()).toHaveFocus();
  });

  it('ist der Balken inzwischen weg: „Neuer Termin“', async () => {
    mockListEvents.mockResolvedValue([thisMonth(10)]);
    const user = mount({ view: 'calendar' });
    const layer = await openLayer(user, 'Senden');
    // Der Typ-Filter blendet den Balken aus, während der Dialog offen ist.
    act(() => {
      within(screen.getByRole('group', { name: 'Typ-Filter', hidden: true }))
        .getByRole('button', { name: 'Gig', hidden: true })
        .click();
    });

    await close(user, layer, 'Abbrechen');

    expect(newEventButton()).toHaveFocus();
  });
});

describe('Absage von der Terminseite', () => {
  it('fällt die Zeile danach aus dem Filter: „Neuer Termin“', async () => {
    const user = mount();
    await screen.findByText('Sommerfest');
    await user.click(
      within(screen.getByRole('group', { name: 'Status-Filter' })).getByRole('button', {
        name: 'Abgesagt',
      }),
    );
    await user.click(within(row()).getByRole('button', { name: 'Bestätigt' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Abgesagt' }));
    const layer = await screen.findByRole('alertdialog');
    await settleFrames();
    const answer = holdReload();

    await user.click(within(layer).getByRole('button', { name: 'Absagen, E-Mail jetzt nicht' }));
    await settleFrames();
    await answer([{ ...FEST, status: 'CANCELLED' }]);

    noDialog();
    expect(screen.queryByText('Sommerfest')).not.toBeInTheDocument();
    expect(newEventButton()).toHaveFocus();
  });
});

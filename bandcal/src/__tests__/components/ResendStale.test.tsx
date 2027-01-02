import { describe, it, expect, vi, beforeEach, afterEach, type MockInstance } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { format } from 'date-fns';
import { toast } from 'sonner';
import Events from '@/routes/Events';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, SendResult } from '@/lib/api';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { resetPendingDeletesForTests, scheduleEventDelete } from '@/lib/pendingDeletes';
import { settleFrames } from '@/test/settleFrames';

// D-42: „Erneut senden“ aus der stehenden Meldung nach einem Teilversand, mit der echten Terminseite.

const mockListEvents = vi.fn();
const mockSendInvitation = vi.fn();
const mockUpdateEvent = vi.fn();
/** Mitgeschickte Sequenz je Versand (D-39). */
const sentSequence = vi.fn();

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
// Der Sammeldialog zählt als offener Dialog; sein Inhalt spielt hier keine Rolle.
vi.mock('@/components/icloud/ImportTab', () => ({
  ImportTab: ({ onForwardBatch }: { onForwardBatch: (events: []) => void }) => (
    <button type="button" onClick={() => onForwardBatch([])}>
      Stapel weiterleiten
    </button>
  ),
}));
vi.mock('@/components/icloud/BatchForwardDialog', () => ({
  BatchForwardDialog: ({ open }: { open: boolean }) =>
    open ? <div role="dialog" aria-label="Sammelweg" /> : null,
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
      getEventMembersBatch: () => Promise.resolve({ '1': [1], '2': [1] }),
      getEventMembers: () => Promise.resolve([1]),
      getConflictsForEvents: () => Promise.resolve([]),
      checkConflicts: () => Promise.resolve([]),
      checkSendConflicts: () => Promise.resolve([]),
      getSendStatusesBatch: () => Promise.resolve({}),
      getEventSendStatus: () => Promise.resolve(null),
      getSettings: () => Promise.resolve(mockSettings),
      getDbPath: () => Promise.resolve({ path: 'test.sqlite' }),
      eventDeleteRemovesIcloudOriginal: () => Promise.resolve('none'),
      updateEvent: () => mockUpdateEvent() as Promise<unknown>,
      sendEventInvitation: (id: number, expectedSequence?: number) => {
        sentSequence(expectedSequence);
        return mockSendInvitation(id) as Promise<unknown>;
      },
    },
  };
});

const PARTIAL: SendResult = { succeeded: 1, failed: 1, skipped: 0, errors: ['Postfach voll'] };
const DONE: SendResult = { succeeded: 1, failed: 0, skipped: 0, errors: [] };
const STALE: SendResult = { succeeded: 0, failed: 0, skipped: 0, errors: [], stale: true };

const STALE_TEXT = 'Nicht gesendet: Der Termin wurde inzwischen geändert.';
const OPEN_AGAIN = `${STALE_TEXT} Öffne ihn und sende ihn erneut.`;
const GONE = 'Der Termin wurde nicht gefunden. Die Liste wurde neu geladen.';
const WITH_ACTION = {
  duration: Infinity,
  action: { label: 'Sendedialog öffnen', onClick: expect.any(Function) as unknown },
};

/** Die Kalenderansicht zeigt nur den laufenden Monat. */
const MONTH = format(new Date(), 'yyyy-MM');
const FEST: BandEvent = {
  ...mockEvent,
  id: 1,
  uid: 'uid-fest',
  title: 'Sommerfest',
  event_type: 'Gig',
  status: 'CONFIRMED',
  sequence: 2,
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};
const PROBE: BandEvent = { ...FEST, id: 2, uid: 'uid-probe', title: 'Zweite Probe' };
/** Derselbe Termin, inzwischen auf 19 Uhr verlegt. */
const moved = (event: BandEvent): BandEvent => ({
  ...event,
  sequence: 3,
  start_at: event.start_at.replace('T18:', 'T19:'),
});
const NEW_TIME = /19:00 bis 22:00 Uhr/;

type User = ReturnType<typeof userEvent.setup>;

function mount(view?: 'calendar') {
  const user = userEvent.setup();
  const { unmount } = render(
    <MemoryRouter>
      <Events defaultView={view} />
    </MemoryRouter>,
  );
  return { user, unmount };
}

const row = (id: number) => document.querySelector<HTMLElement>(`[data-list-event-id="${id}"]`)!;

const editDialog = () => screen.findByRole('dialog', { name: 'Termin bearbeiten' });

async function openEdit(user: User, id: number) {
  await user.click(row(id));
  return editDialog();
}

async function openSendFromEdit(user: User, id: number) {
  const edit = await openEdit(user, id);
  await user.click(within(edit).getByRole('button', { name: 'Einladung senden' }));
  return screen.findByRole('alertdialog');
}

async function openSendFromPopup(user: User, title: string) {
  await user.click(await screen.findByTitle(title));
  await user.click(
    within(await screen.findByRole('dialog')).getByRole('button', { name: 'Senden' }),
  );
  return screen.findByRole('alertdialog');
}

async function clickSend(user: User, layer: HTMLElement) {
  const send = within(layer).getByRole('button', { name: 'Senden' });
  await waitFor(() => expect(send).toBeEnabled());
  await user.click(send);
  await waitFor(() => expect(layer).not.toBeInTheDocument());
  await settleFrames();
}

async function closeEdit(user: User) {
  await user.click(screen.getByRole('button', { name: 'Abbrechen' }));
  await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
}

/** Erster Versand aus dem Termin-Dialog scheitert teilweise, der Termin-Dialog bleibt offen. */
async function partialFromEdit() {
  const view = mount();
  await screen.findByText('Sommerfest');
  await clickSend(view.user, await openSendFromEdit(view.user, 1));
  return view;
}

/** Erster Versand aus dem Kalender-Popup scheitert teilweise, alles ist zu. */
async function partialFromPopup() {
  mockListEvents.mockResolvedValue(calendarEvents);
  const view = mount('calendar');
  await clickSend(view.user, await openSendFromPopup(view.user, 'Sommerfest'));
  return view;
}

const inMonth = (event: BandEvent, day: number): BandEvent => ({
  ...event,
  start_at: `${MONTH}-${day}T18:00:00.000Z`,
  end_at: `${MONTH}-${day}T22:00:00.000Z`,
});
const CAL_FEST = inMonth(FEST, 10);
const calendarEvents = [CAL_FEST, inMonth(PROBE, 12)];

/** Klick auf die Aktion der zuletzt gezeigten Meldung mit diesem Text. */
async function clickToastAction(text?: string) {
  const calls = vi
    .mocked(toast.warning)
    .mock.calls.filter(([message]) => text === undefined || message === text);
  const call = calls[calls.length - 1];
  const options = call?.[1] as unknown as { action: { onClick: () => void } };
  await act(async () => {
    options.action.onClick();
    await Promise.resolve();
  });
  await settleFrames();
}

/** „Erneut senden“, während der Termin inzwischen so aussieht wie `after`. */
async function retry(after: BandEvent[]) {
  mockListEvents.mockResolvedValue(after);
  await clickToastAction();
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => (resolve = res));
  return { promise, resolve };
}

beforeEach(() => {
  vi.clearAllMocks();
  resetSyncActivityForTests({ idle: true });
  resetPendingDeletesForTests();
  localStorage.clear();
  mockListEvents.mockResolvedValue([FEST, PROBE]);
  mockSendInvitation.mockReset();
  mockSendInvitation
    .mockResolvedValueOnce(PARTIAL)
    .mockResolvedValueOnce(STALE)
    .mockResolvedValue(DONE);
});

afterEach(() => {
  resetPendingDeletesForTests();
});

/** Der Sendedialog ist offen, zeigt die neue Zeit und schickt erst nach neuem Klick. */
async function expectFreshSendDialog(user: User) {
  const layer = await screen.findByRole('alertdialog');
  expect(await within(layer).findByText(NEW_TIME)).toBeInTheDocument();
  expect(mockSendInvitation).toHaveBeenCalledTimes(2);

  await clickSend(user, layer);

  expect(sentSequence.mock.calls).toEqual([[2], [2], [3]]);
}

describe('„Erneut senden“ bei geändertem Termin, alles zu', () => {
  it('aus dem Kalender-Popup: Sendedialog mit dem neuen Stand', async () => {
    const { user } = await partialFromPopup();

    await retry([moved(CAL_FEST), calendarEvents[1]]);

    await expectFreshSendDialog(user);
  });

  it('aus dem inzwischen geschlossenen Termin-Dialog: Sendedialog mit dem neuen Stand', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);

    await retry([moved(FEST), PROBE]);

    expect(screen.queryByRole('dialog', { hidden: true })).not.toBeInTheDocument();
    await expectFreshSendDialog(user);
  });

  it('Antwort ohne stale: es wird gesendet, kein Dialog', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    mockSendInvitation.mockReset();
    mockSendInvitation.mockResolvedValue(DONE);

    await retry([FEST, PROBE]);

    expect(toast.success).toHaveBeenCalledWith('1/1 Einladungen gesendet', { duration: 4000 });
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(sentSequence.mock.calls).toEqual([[2], [2]]);
  });

  it('Termin verschwunden: Meldung dazu, kein Dialog', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);

    await retry([PROBE]);

    expect(toast.error).toHaveBeenCalledWith(GONE);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('Termin zum Löschen vorgemerkt: wie verschwunden', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    await act(async () => {
      await scheduleEventDelete(FEST);
    });

    await retry([FEST, PROBE]);

    expect(toast.error).toHaveBeenCalledWith(GONE);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('Liste lädt nicht: Meldung mit Aktion, die den Dialog später öffnet', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    mockListEvents.mockRejectedValue('weg');

    await clickToastAction();

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();

    mockListEvents.mockResolvedValue([moved(FEST), PROBE]);
    await clickToastAction(STALE_TEXT);

    await expectFreshSendDialog(user);
  });
});

describe('„Erneut senden“ bei geändertem Termin, Termin-Dialog offen', () => {
  it('derselbe Termin, nichts ungespeichert: dessen Sendedialog öffnet sich', async () => {
    const { user } = await partialFromEdit();

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenCalledTimes(1);
    // Das Termin-Fenster bleibt darunter stehen (verdeckt, deshalb über den Titel).
    expect(screen.getByText('Termin bearbeiten')).toBeInTheDocument();
    await expectFreshSendDialog(user);
  });

  it('mit ungespeicherten Eingaben: bleibt, die Aktion öffnet nach dem Schließen', async () => {
    const { user } = await partialFromEdit();
    const title = screen.getByRole('textbox', { name: /Titel/ });
    await user.type(title, ' neu');

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(title).toHaveValue('Sommerfest neu');

    await user.click(screen.getByRole('button', { name: 'Abbrechen' }));
    await user.click(await screen.findByRole('button', { name: 'Verwerfen' }));
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await clickToastAction(STALE_TEXT);

    await expectFreshSendDialog(user);
  });

  it('ein anderer Termin: bleibt, die Aktion öffnet nach dem Schließen', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    await openEdit(user, 2);

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: /Titel/ })).toHaveValue('Zweite Probe');

    await closeEdit(user);
    await clickToastAction(STALE_TEXT);

    await expectFreshSendDialog(user);
  });

  it('Löschrückfrage darüber: kein Sendedialog dazu', async () => {
    const { user } = await partialFromEdit();
    await user.click(screen.getByRole('button', { name: 'Termin löschen' }));
    await screen.findByRole('alertdialog');

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.getAllByRole('alertdialog', { hidden: true })).toHaveLength(1);
  });

  it('Speicherkonflikt darüber: kein Sendedialog dazu', async () => {
    const { user } = await partialFromEdit();
    mockUpdateEvent.mockResolvedValue({ kind: 'conflict', sequence: 3, status: 'CONFIRMED' });
    await user.click(screen.getByRole('button', { name: 'Speichern' }));
    await screen.findByRole('alertdialog');

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.getAllByRole('alertdialog', { hidden: true })).toHaveLength(1);
  });

  it('wieder geöffnet und dort schon im Sendedialog: Meldung statt stillem Nichts', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    const layer = await openSendFromEdit(user, 1);

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.getByRole('alertdialog')).toBe(layer);
  });
});

describe('„Erneut senden“ bei geändertem Termin, andere Dialoge der Seite', () => {
  it('Sendedialog eines anderen Termins: bleibt', async () => {
    const { user } = await partialFromPopup();
    const layer = await openSendFromPopup(user, 'Zweite Probe');

    await retry([moved(CAL_FEST), calendarEvents[1]]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.getByRole('alertdialog')).toBe(layer);
    expect(within(layer).getByText('Zweite Probe')).toBeInTheDocument();
  });

  it('Absagedialog: bleibt', async () => {
    const cancelled: BandEvent = { ...calendarEvents[1], status: 'CANCELLED' };
    mockListEvents.mockResolvedValue([CAL_FEST, cancelled]);
    const { user } = mount('calendar');
    await clickSend(user, await openSendFromPopup(user, 'Sommerfest'));
    await user.click(await screen.findByTitle('Zweite Probe'));
    await user.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: 'Absage' }),
    );
    const layer = await screen.findByRole('alertdialog');

    await retry([moved(CAL_FEST), cancelled]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.getByRole('alertdialog')).toBe(layer);
    expect(screen.getAllByRole('alertdialog', { hidden: true })).toHaveLength(1);
  });

  it('Sammeldialog: bleibt', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    await user.click(screen.getByRole('button', { name: 'iCloud-Import' }));
    await user.click(screen.getByRole('button', { name: 'Stapel weiterleiten' }));

    await retry([moved(FEST), PROBE]);

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(screen.getByRole('dialog', { name: 'Sammelweg' })).toBeInTheDocument();
  });

  it('geht während des Ladens ein Dialog auf, bleibt er unberührt', async () => {
    const { user } = await partialFromEdit();
    await closeEdit(user);
    const list = deferred<BandEvent[]>();
    mockListEvents.mockReturnValue(list.promise);

    await clickToastAction();
    await user.click(screen.getByRole('button', { name: 'Neuer Termin' }));
    await screen.findByRole('dialog', { name: 'Neuer Termin' });
    await act(async () => {
      list.resolve([moved(FEST), PROBE]);
      await list.promise;
    });
    await settleFrames();

    expect(toast.warning).toHaveBeenLastCalledWith(STALE_TEXT, WITH_ACTION);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(screen.getByRole('dialog', { name: 'Neuer Termin' })).toBeInTheDocument();
  });
});

describe('„Erneut senden“ bei geändertem Termin, Terminseite verlassen', () => {
  let consoleError: MockInstance<typeof console.error>;

  beforeEach(() => {
    consoleError = vi.spyOn(console, 'error');
  });
  afterEach(() => consoleError.mockRestore());

  function expectPlainMessage() {
    expect(toast.warning).toHaveBeenLastCalledWith(OPEN_AGAIN, { duration: Infinity });
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(consoleError).not.toHaveBeenCalled();
  }

  it.each([
    ['Termin-Dialog zu', true],
    ['Termin-Dialog beim Verlassen noch offen', false],
  ])('%s: Meldung ohne Aktion', async (_name, close) => {
    const { user, unmount } = await partialFromEdit();
    if (close) await closeEdit(user);
    unmount();
    consoleError.mockClear();
    const reads = mockListEvents.mock.calls.length;

    await retry([moved(FEST), PROBE]);

    expectPlainMessage();
    expect(mockListEvents).toHaveBeenCalledTimes(reads);
  });

  it('während des Ladens verlassen: Meldung ohne Aktion', async () => {
    const { user, unmount } = await partialFromEdit();
    await closeEdit(user);
    const list = deferred<BandEvent[]>();
    mockListEvents.mockReturnValue(list.promise);
    await clickToastAction();
    unmount();
    consoleError.mockClear();

    await act(async () => {
      list.resolve([moved(FEST), PROBE]);
      await list.promise;
    });
    await settleFrames();

    expectPlainMessage();
  });
});

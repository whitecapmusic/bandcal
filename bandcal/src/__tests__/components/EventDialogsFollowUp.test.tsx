import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { format } from 'date-fns';
import { toast } from 'sonner';
import Events from '@/routes/Events';
import { SendDialog } from '@/components/events/SendDialog';
import { CancelDialog } from '@/components/events/CancelDialog';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, SendResult } from '@/lib/api';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { settleFrames } from '@/test/settleFrames';

const mockListEvents = vi.fn();
const mockSendInvitation = vi.fn();
const mockSendCancel = vi.fn();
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
      sendEventInvitation: (id: number, expectedSequence?: number) => {
        sentSequence(expectedSequence);
        return mockSendInvitation(id) as Promise<unknown>;
      },
      sendEventCancel: () => mockSendCancel() as Promise<unknown>,
    },
  };
});

const FEST: BandEvent = {
  ...mockEvent,
  id: 1,
  uid: 'uid-fest',
  title: 'Sommerfest',
  event_type: 'Gig',
  status: 'CONFIRMED',
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};
const PROBE: BandEvent = { ...FEST, id: 2, uid: 'uid-probe', title: 'Zweite Probe' };

function thisMonth(event: BandEvent, day: number): BandEvent {
  const prefix = `${format(new Date(), 'yyyy-MM')}-${day}`;
  return { ...event, start_at: `${prefix}T18:00:00.000Z`, end_at: `${prefix}T20:00:00.000Z` };
}

const PARTIAL: SendResult = { succeeded: 1, failed: 1, skipped: 0, errors: ['Postfach voll'] };
const DONE: SendResult = { succeeded: 1, failed: 0, skipped: 0, errors: [] };
const STALE: SendResult = { succeeded: 0, failed: 0, skipped: 0, errors: [], stale: true };
const OPEN_AGAIN =
  'Nicht gesendet: Der Termin wurde inzwischen geändert. Öffne ihn und sende ihn erneut.';

function mount(view?: 'calendar') {
  const user = userEvent.setup();
  render(
    <MemoryRouter>
      <Events defaultView={view} />
    </MemoryRouter>,
  );
  return user;
}

type User = ReturnType<typeof userEvent.setup>;

const row = (id: number) => document.querySelector<HTMLElement>(`[data-list-event-id="${id}"]`)!;

beforeEach(() => {
  vi.clearAllMocks();
  resetSyncActivityForTests({ idle: true });
  localStorage.clear();
  mockListEvents.mockResolvedValue([FEST, PROBE]);
});

// Radix' AlertDialog setzt `preventDefault` auf jeden Klick daneben selbst, hinter allen Props.
// Deshalb brauchen beide kein `keepOpenForToast`; diese Fälle halten das fest.
describe('Klick auf eine Meldung lässt die Rückfrage offen', () => {
  const dialogs = {
    Sendedialog: (onOpenChange: (open: boolean) => void) => (
      <SendDialog open onOpenChange={onOpenChange} event={FEST} onSent={vi.fn()} />
    ),
    Absagedialog: (onOpenChange: (open: boolean) => void) => (
      <CancelDialog open onOpenChange={onOpenChange} event={FEST} onCancelled={vi.fn()} />
    ),
  };

  it.each(Object.entries(dialogs))('%s', async (_name, dialog) => {
    const user = userEvent.setup({ pointerEventsCheck: 0 });
    const onOpenChange = vi.fn();
    render(
      <>
        <ol data-sonner-toaster="">
          <li data-sonner-toast="">Meldung</li>
        </ol>
        {dialog(onOpenChange)}
      </>,
    );
    // Radix hört erst im nächsten Takt auf Klicks daneben.
    await settleFrames();

    await user.click(screen.getByText('Meldung'));

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
  });
});

describe('Absagedialog im Termin-Dialog: Termin fehlt in der Datenbank (D-24)', () => {
  const abgesagt: BandEvent = { ...FEST, status: 'CANCELLED' };

  async function failingSend(after: BandEvent[]) {
    mockListEvents.mockResolvedValue([abgesagt]);
    const user = mount();
    await screen.findByText('Sommerfest');
    row(1).focus();
    await user.keyboard('{Enter}');
    const edit = await screen.findByRole('dialog', { name: 'Termin bearbeiten' });
    await user.click(within(edit).getByRole('button', { name: 'Absage senden' }));
    const layer = await screen.findByRole('alertdialog');
    mockListEvents.mockResolvedValue(after);
    mockSendCancel.mockRejectedValue('Query returned no rows');
    await user.click(within(layer).getByRole('button', { name: 'Absage senden' }));
    await settleFrames();
  }

  it('meldet wie die Terminseite, schließt beide Dialoge, Fokus auf „Neuer Termin“', async () => {
    await failingSend([]);

    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        'Der Termin wurde nicht gefunden. Die Liste wurde neu geladen.',
      ),
    );
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Neuer Termin' })).toHaveFocus();
  });

  it('ist der Termin noch da, bleibt der echte Fehler und beide Dialoge bleiben', async () => {
    await failingSend([abgesagt]);

    expect(toast.error).toHaveBeenCalledWith('Absage fehlgeschlagen: Query returned no rows', {
      duration: Infinity,
    });
    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
  });
});

describe('„Erneut senden“ schließt nur den eigenen Sendedialog', () => {
  /** Die Aktion der stehenden Meldung aus dem ersten, teilweise gescheiterten Versand. */
  function retryAction(): () => void {
    const options = vi.mocked(toast.warning).mock.calls[0]?.[1] as unknown as {
      action: { onClick: () => void };
    };
    return options.action.onClick;
  }

  async function sendFromLayer(user: User) {
    const layer = await screen.findByRole('alertdialog');
    const send = within(layer).getByRole('button', { name: 'Senden' });
    await waitFor(() => expect(send).toBeEnabled());
    await user.click(send);
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
  }

  async function runRetry() {
    const retry = retryAction();
    await act(async () => {
      retry();
      await Promise.resolve();
    });
    await settleFrames();
  }

  async function retryWhileOtherIsOpen() {
    await runRetry();

    expect(mockSendInvitation.mock.calls).toEqual([[1], [1]]);
    expect(toast.success).toHaveBeenCalledWith('1/1 Einladungen gesendet', { duration: 4000 });
    const layer = screen.getByRole('alertdialog');
    expect(within(layer).getByText('Zweite Probe')).toBeInTheDocument();
  }

  beforeEach(() => {
    mockSendInvitation.mockResolvedValueOnce(PARTIAL).mockResolvedValue(DONE);
  });

  it('aus dem Termin-Dialog', async () => {
    const user = mount();
    await screen.findByText('Sommerfest');
    const openSend = async (id: number) => {
      await user.click(row(id));
      const edit = await screen.findByRole('dialog', { name: 'Termin bearbeiten' });
      await user.click(within(edit).getByRole('button', { name: 'Einladung senden' }));
    };
    await openSend(1);
    await sendFromLayer(user);
    await user.click(screen.getByRole('button', { name: 'Abbrechen' }));
    await openSend(2);
    await screen.findByRole('alertdialog');

    await retryWhileOtherIsOpen();
  });

  /** Kalender mit beiden Terminen; `openSend` öffnet den Sendedialog über das Popup. */
  function mountCalendar() {
    mockListEvents.mockResolvedValue([thisMonth(FEST, 10), thisMonth(PROBE, 12)]);
    const user = mount('calendar');
    const openSend = async (title: string) => {
      await user.click(await screen.findByTitle(title));
      await user.click(
        within(await screen.findByRole('dialog')).getByRole('button', { name: 'Senden' }),
      );
    };
    return { user, openSend };
  }

  it('aus dem Kalender-Popup', async () => {
    const { user, openSend } = mountCalendar();
    await openSend('Sommerfest');
    await sendFromLayer(user);
    await openSend('Zweite Probe');
    await screen.findByRole('alertdialog');

    await retryWhileOtherIsOpen();
  });

  // D-39: Der Termin wurde seit dem ersten Versand geändert.
  it.each([
    ['Dialog zu', null],
    ['anderer Termin offen', 'Zweite Probe'],
  ])('veralteter Stand, %s: nur die Meldung', async (_name, other) => {
    mockSendInvitation.mockReset();
    mockSendInvitation.mockResolvedValueOnce(PARTIAL).mockResolvedValue(STALE);
    const { user, openSend } = mountCalendar();
    await openSend('Sommerfest');
    await sendFromLayer(user);
    if (other) await openSend(other);
    await settleFrames();
    vi.mocked(toast.info).mockClear();

    await runRetry();

    expect(toast.warning).toHaveBeenLastCalledWith(OPEN_AGAIN, { duration: Infinity });
    expect(toast.info).not.toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
    if (!other) {
      expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
      return;
    }
    const layer = screen.getByRole('alertdialog');
    expect(within(layer).getByText(other)).toBeInTheDocument();
    expect(within(layer).getByRole('status')).toBeEmptyDOMElement();
    expect(within(layer).getByRole('button', { name: 'Senden' })).toBeEnabled();
    expect(within(layer).queryByText(/hat sich geändert/)).not.toBeInTheDocument();
  });
});

// D-39: Beide Öffner reichen ein Momentanobjekt herein. Im Termin-Dialog schlösse `onSent`
// den Sendedialog, deshalb darf er bei `stale` nicht gerufen werden.
describe('Veralteter Stand hält den Sendedialog beider Öffner offen', () => {
  const at = (sequence: number, location: string): BandEvent => ({
    ...thisMonth(FEST, 10),
    sequence,
    location,
  });

  it.each([
    ['Termin-Dialog', undefined],
    ['Kalender-Popup', 'calendar' as const],
  ])('%s', async (_name, view) => {
    mockListEvents.mockResolvedValue([at(2, 'Proberaum')]);
    mockSendInvitation.mockReset();
    mockSendInvitation.mockResolvedValueOnce(STALE).mockResolvedValue(DONE);
    const user = mount(view);
    let openSend: () => Promise<void>;
    if (view) {
      await user.click(await screen.findByTitle('Sommerfest'));
      const popup = await screen.findByRole('dialog');
      openSend = () => user.click(within(popup).getByRole('button', { name: 'Senden' }));
    } else {
      await screen.findByText('Sommerfest');
      await user.click(row(1));
      const edit = await screen.findByRole('dialog', { name: 'Termin bearbeiten' });
      openSend = () => user.click(within(edit).getByRole('button', { name: 'Einladung senden' }));
    }
    // Seit dem Öffnen geändert: Der Sendedialog liest selbst.
    mockListEvents.mockResolvedValue([at(3, 'Club')]);
    await openSend();

    const layer = await screen.findByRole('alertdialog');
    expect(await within(layer).findByText('Ort: Club')).toBeInTheDocument();
    mockListEvents.mockResolvedValue([at(4, 'Halle')]);
    const send = () => within(layer).getByRole('button', { name: 'Senden' });
    await user.click(send());

    expect(await within(layer).findByText('Ort: Halle')).toBeInTheDocument();
    await settleFrames();
    expect(screen.getByRole('alertdialog')).toBe(layer);
    expect(within(layer).getByRole('status')).toHaveTextContent(
      'Der Termin hat sich geändert (Ort). Bitte prüfe ihn vor dem Senden.',
    );
    expect(toast.info).not.toHaveBeenCalled();
    expect(sentSequence.mock.calls).toEqual([[3]]);

    await waitFor(() => expect(send()).toBeEnabled());
    await user.click(send());
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    expect(sentSequence.mock.calls).toEqual([[3], [4]]);
  });
});

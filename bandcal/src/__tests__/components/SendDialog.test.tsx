import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { SendDialog } from '@/components/events/SendDialog';
import { mockEvent, mockSendStatus } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, SendProgress, SendResult } from '@/lib/api';

// MAIL-10: send_progress ist ein globaler Tauri-Bus. Der Dialog darf nur auf
// Fortschritt seines eigenen Termins reagieren. Getestet wird die Naht: der
// echte Dialog mit echtem Listener-Callback und einem Event-Payload.

const mockCheckSendConflicts = vi.fn();
const mockGetEventSendStatus = vi.fn();
const mockSendEventInvitation = vi.fn();
const mockListen = vi.fn();
const mockListEvents = vi.fn();
/** Der Mock ist nicht reaktiv: Wert ändern, dann `rerender`. */
let isSyncing = false;

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing, caldavSyncError: null }),
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: unknown[]) => mockListen(...args) as Promise<() => void>,
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listEvents: () => mockListEvents() as Promise<unknown>,
      checkSendConflicts: (...args: unknown[]) =>
        mockCheckSendConflicts(...args) as Promise<unknown>,
      getEventSendStatus: (...args: unknown[]) =>
        mockGetEventSendStatus(...args) as Promise<unknown>,
      sendEventInvitation: (...args: unknown[]) =>
        mockSendEventInvitation(...args) as Promise<unknown>,
    },
  };
});

import { toast } from 'sonner';
import { showApiError } from '@/lib/errors';

const EVENT = { ...mockEvent, id: 7 };

let progressHandler: ((ev: { payload: SendProgress }) => void) | null = null;
let unlistenSpy: ReturnType<typeof vi.fn>;
let resolveSend: ((r: SendResult) => void) | null = null;

function emit(payload: Partial<SendProgress>) {
  act(() => {
    progressHandler?.({
      payload: {
        event_id: 7,
        current: 0,
        total: 0,
        member_name: '',
        success: true,
        ...payload,
      },
    });
  });
}

async function renderAndStartSend() {
  const onSent = vi.fn();
  const onOpenChange = vi.fn();
  render(<SendDialog open onOpenChange={onOpenChange} event={EVENT} onSent={onSent} />);
  const sendBtn = await screen.findByRole('button', { name: /^Senden$/ });
  await waitFor(() => expect(sendBtn).not.toBeDisabled());
  fireEvent.click(sendBtn);
  await waitFor(() => expect(progressHandler).not.toBeNull());
  return { onSent, onOpenChange };
}

async function finishSend(result: SendResult) {
  await act(async () => {
    resolveSend?.(result);
    await Promise.resolve();
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  progressHandler = null;
  resolveSend = null;
  isSyncing = false;
  mockListEvents.mockResolvedValue([EVENT]);
  unlistenSpy = vi.fn();
  mockListen.mockImplementation((_name: string, cb: typeof progressHandler) => {
    progressHandler = cb;
    return Promise.resolve(unlistenSpy);
  });
  mockCheckSendConflicts.mockResolvedValue([]);
  mockGetEventSendStatus.mockResolvedValue(mockSendStatus);
  mockSendEventInvitation.mockImplementation(
    () =>
      new Promise<SendResult>((resolve) => {
        resolveSend = resolve;
      }),
  );
});

describe('SendDialog MAIL-10 event filter', () => {
  it('ignores send_progress of a foreign event and shows its own', async () => {
    await renderAndStartSend();

    // Fremdes Event: darf nichts verändern
    expect(screen.getByText('Wird vorbereitet…')).toBeInTheDocument();
    expect(screen.queryByText(/0\/0 gesendet/)).not.toBeInTheDocument();
    emit({ event_id: 99, current: 1, total: 3, member_name: 'Fremd' });
    expect(screen.queryByText(/1\/3 gesendet/)).not.toBeInTheDocument();
    expect(screen.getByText('Wird vorbereitet…')).toBeInTheDocument();

    // Eigenes Event: wird angezeigt
    emit({ event_id: 7, current: 1, total: 3, member_name: 'Anna' });
    expect(screen.getByText(/1\/3 gesendet/)).toBeInTheDocument();

    await finishSend({ succeeded: 3, failed: 0, skipped: 0, errors: [] });
  });
});

describe('SendDialog MAIL-06 result wording (UI-SPEC S6)', () => {
  it('all skipped -> "Alle Einladungen bereits aktuell"', async () => {
    await renderAndStartSend();
    await finishSend({ succeeded: 0, failed: 0, skipped: 3, errors: [] });
    expect(toast.info).toHaveBeenCalledWith('Alle Einladungen bereits aktuell', {
      description:
        'Alle Empfänger haben den aktuellen Stand schon erhalten. Es wurde keine E-Mail versendet.',
      duration: 4000,
    });
    expect(toast.success).not.toHaveBeenCalled();
    expect(screen.getByRole('status')).toHaveTextContent(
      'Versand abgeschlossen: Alle Einladungen bereits aktuell',
    );
  });

  it('no recipients -> "Keine Empfänger", never "bereits aktuell"', async () => {
    await renderAndStartSend();
    await finishSend({ succeeded: 0, failed: 0, skipped: 0, errors: [] });
    expect(toast.info).toHaveBeenCalledTimes(1);
    expect(toast.info).toHaveBeenCalledWith('Keine Empfänger. Es wurde keine E-Mail versendet.', {
      duration: 4000,
    });
    expect(screen.getByRole('status')).not.toHaveTextContent('bereits aktuell');
  });

  it('partial -> success toast keeps counter and adds skipped description', async () => {
    await renderAndStartSend();
    await finishSend({ succeeded: 2, failed: 0, skipped: 1, errors: [] });
    expect(toast.success).toHaveBeenCalledWith('2/2 Einladungen gesendet', {
      description: '1 bereits aktuell, übersprungen',
      duration: 4000,
    });
  });

  it('plain success without skipped has no description', async () => {
    await renderAndStartSend();
    await finishSend({ succeeded: 2, failed: 0, skipped: 0, errors: [] });
    expect(toast.success).toHaveBeenCalledWith('2/2 Einladungen gesendet', { duration: 4000 });
  });
});

const MAYBE =
  'Bert: Zeitüberschreitung beim Senden nach 60 Sekunden. Die E-Mail ist möglicherweise schon angekommen.';

// SEC-13 / D-23: Der Grund steht auch beim Teilerfolg im Toast. Der sonner-Toast
// ist global und ohne Frist, er bleibt nach dem Schliessen des Dialogs stehen.
describe('SendDialog failed mails (SEC-13)', () => {
  it('partial success shows the first error and the number of further ones', async () => {
    const { onOpenChange } = await renderAndStartSend();
    await finishSend({
      succeeded: 1,
      failed: 2,
      skipped: 0,
      errors: [MAYBE, 'Cora: abgelehnt'],
    });
    expect(toast.warning).toHaveBeenCalledWith('1/3 gesendet, 2 fehlgeschlagen', {
      description: `${MAYBE} (und 1 weiterer Fehler)`,
      duration: Infinity,
      action: expect.any(Object) as unknown,
    });
    expect(toast.success).not.toHaveBeenCalled();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('total failure names the first error and the number of further ones', async () => {
    await renderAndStartSend();
    await finishSend({
      succeeded: 0,
      failed: 3,
      skipped: 0,
      errors: [MAYBE, 'Cora: abgelehnt', 'Dora: abgelehnt'],
    });
    expect(toast.error).toHaveBeenCalledWith(
      `Versand fehlgeschlagen: ${MAYBE} (und 2 weitere Fehler)`,
      { duration: Infinity },
    );
  });
});

// G-09-1 (09-11): has_pending_update heißt jetzt "Termin schuldet Mail", auch bei nie
// versendeten Terminen. Titel und Hinweis dürfen eine Erst-Einladung nie als
// erneuten Versand benennen; die Kopplung an has_sent_request trägt das.
describe('SendDialog G-09-1 Titel und Hinweis', () => {
  it('nie versendet (has_sent_request false) -> "Einladung senden", ohne Hinweis', async () => {
    mockGetEventSendStatus.mockResolvedValue({
      ...mockSendStatus,
      has_pending_update: true,
      has_sent_request: false,
    });
    render(<SendDialog open onOpenChange={vi.fn()} event={EVENT} onSent={vi.fn()} />);
    // Erst nach dem Laden des Status prüfen, sonst bestünde der Test auch vor dem Laden.
    await waitFor(() => expect(screen.queryByText('Lade...')).not.toBeInTheDocument());
    expect(screen.getByText('Einladung senden')).toBeInTheDocument();
    expect(screen.queryByText('Einladung erneut senden')).not.toBeInTheDocument();
    expect(
      screen.queryByText('Noch nicht alle Mitglieder haben den aktuellen Stand erhalten'),
    ).not.toBeInTheDocument();
  });

  it('schon versendet und ausstehend -> "Einladung erneut senden" mit neuem Hinweis', async () => {
    mockGetEventSendStatus.mockResolvedValue({
      ...mockSendStatus,
      has_pending_update: true,
      has_sent_request: true,
      has_pending_member: true,
    });
    render(<SendDialog open onOpenChange={vi.fn()} event={EVENT} onSent={vi.fn()} />);
    expect(await screen.findByText('Einladung erneut senden')).toBeInTheDocument();
    expect(
      screen.getByText('Noch nicht alle Mitglieder haben den aktuellen Stand erhalten'),
    ).toBeInTheDocument();
  });
});

// IN-03 (09-REVIEW): schuldet der Termin nur noch die Absage an ausgetragene Mitglieder
// (has_pending_member false), darf der Dialog weder "Einladung erneut senden" noch den
// Hinweis auf fehlende Mitglieder zeigen. Das Senden selbst verschickt das CANCEL bereits.
describe('SendDialog IN-03 reine Absage-Schuld', () => {
  const CANCEL_ONLY = {
    ...mockSendStatus,
    has_pending_update: true,
    has_sent_request: true,
    has_current_recipient: true,
    has_pending_member: false,
  };

  it('zeigt Titel, Beschreibung und Hinweis im Absage-Wortlaut', async () => {
    mockGetEventSendStatus.mockResolvedValue(CANCEL_ONLY);
    render(<SendDialog open onOpenChange={vi.fn()} event={EVENT} onSent={vi.fn()} />);
    expect(await screen.findByText('Offene Absage senden')).toBeInTheDocument();
    expect(
      screen.getByText('Versende die Absage mit ICS-Anhang an ausgetragene Mitglieder.'),
    ).toBeInTheDocument();
    expect(
      screen.getByText(
        'Alle aktuellen Mitglieder haben den aktuellen Stand. Offen ist nur noch die Absage an ausgetragene Mitglieder.',
      ),
    ).toBeInTheDocument();
    expect(screen.queryByText('Einladung erneut senden')).not.toBeInTheDocument();
    expect(
      screen.queryByText('Noch nicht alle Mitglieder haben den aktuellen Stand erhalten'),
    ).not.toBeInTheDocument();
  });

  // Gegencheck 261213-0ki: "N Empfänger" zählt die aktuellen Mitglieder, die im
  // Absage-Fall alle übersprungen werden; neben "Offene Absage senden" wäre die Zahl falsch.
  it('blendet die Empfängerzahl aus, die normale Einladung zeigt sie weiter', async () => {
    mockGetEventSendStatus.mockResolvedValue(CANCEL_ONLY);
    const { unmount } = render(
      <SendDialog open onOpenChange={vi.fn()} event={EVENT} onSent={vi.fn()} />,
    );
    expect(await screen.findByText('Offene Absage senden')).toBeInTheDocument();
    expect(screen.queryByText(/^\d+ Empfänger$/)).not.toBeInTheDocument();
    unmount();

    mockGetEventSendStatus.mockResolvedValue({ ...CANCEL_ONLY, has_pending_member: true });
    render(<SendDialog open onOpenChange={vi.fn()} event={EVENT} onSent={vi.fn()} />);
    expect(await screen.findByText('Einladung erneut senden')).toBeInTheDocument();
    expect(screen.getByText(/^\d+ Empfänger$/)).toBeInTheDocument();
  });

  it('Erfolgs-Toast sagt "Absagen gesendet", nie "Einladungen gesendet"', async () => {
    mockGetEventSendStatus.mockResolvedValue(CANCEL_ONLY);
    await renderAndStartSend();
    await finishSend({ succeeded: 1, failed: 0, skipped: 2, errors: [] });
    expect(toast.success).toHaveBeenCalledWith('1/1 Absagen gesendet', {
      description: '2 bereits aktuell, übersprungen',
      duration: 4000,
    });
    expect(toast.success).not.toHaveBeenCalledWith('1/1 Einladungen gesendet', expect.anything());
  });
});

// D-39/D-41: Gezeigt wird die Zeile aus der Datenbank, und genau deren Sequenz geht mit.
const PASSED: BandEvent = { ...EVENT, sequence: 2, location: 'Proberaum' };
const NEWER: BandEvent = {
  ...PASSED,
  sequence: 3,
  start_at: '2026-06-06T20:00:00.000Z',
  end_at: '2026-06-06T23:00:00.000Z',
  location: 'Club XYZ',
};
const HINT_ZEIT_ORT = 'Der Termin hat sich geändert (Zeit, Ort). Bitte prüfe ihn vor dem Senden.';
const HINT_ORT = 'Der Termin hat sich geändert (Ort). Bitte prüfe ihn vor dem Senden.';
const LOAD_FAILED = 'Sende-Dialog konnte nicht geladen werden';

const sendButton = () => screen.getByRole('button', { name: /^Senden$/ });
const flush = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

async function renderLoaded(event: BandEvent = PASSED) {
  const onSent = vi.fn();
  const onOpenChange = vi.fn();
  const dialog = (shown: BandEvent, open = true) => (
    <SendDialog open={open} onOpenChange={onOpenChange} event={shown} onSent={onSent} />
  );
  const view = render(dialog(event));
  await flush();
  return {
    onSent,
    onOpenChange,
    show: (shown: BandEvent, open = true) => view.rerender(dialog(shown, open)),
    /** Ein Sync läuft an und endet bei offenem Dialog. */
    sync: async (shown: BandEvent = event) => {
      isSyncing = true;
      view.rerender(dialog(shown));
      isSyncing = false;
      view.rerender(dialog(shown));
      await flush();
    },
  };
}

/** Der Hinweis steht sichtbar im Dialog und in der Live-Region. */
function expectHint(text: string) {
  expect(screen.getByRole('status')).toHaveTextContent(text);
  expect(screen.getByText(text, { selector: 'p' })).toBeInTheDocument();
}

describe('SendDialog Anzeige aus der Datenbank (D-39, D-41)', () => {
  it('zeigt den neuen Stand und schickt dessen Sequenz', async () => {
    mockListEvents.mockResolvedValue([{ ...NEWER, id: 8, uid: 'anderer' }, NEWER]);
    await renderLoaded();

    expect(screen.getByText('Samstag, 6. Juni 2026, 20:00 bis 23:00 Uhr')).toBeInTheDocument();
    expect(screen.getByText('Ort: Club XYZ')).toBeInTheDocument();
    expectHint(HINT_ZEIT_ORT);

    fireEvent.click(sendButton());
    await flush();
    expect(mockSendEventInvitation).toHaveBeenCalledWith(7, 3);
  });

  it('ohne Ort und ohne Änderung: „nicht angegeben“, kein Hinweis', async () => {
    const ohne = { ...PASSED, location: null };
    mockListEvents.mockResolvedValue([ohne]);
    await renderLoaded(ohne);

    expect(screen.getByText('Ort: nicht angegeben')).toBeInTheDocument();
    expect(screen.queryByText(/hat sich geändert/)).not.toBeInTheDocument();
  });

  it.each([
    ['Titel', { title: 'Neu' }],
    ['Beschreibung', { description: 'Neu' }],
    ['Status', { status: 'CONFIRMED' as const }],
    ['Teilnehmer', {}],
  ])('der Hinweis nennt „%s“', async (name, change) => {
    mockListEvents.mockResolvedValue([{ ...PASSED, sequence: 3, ...change }]);
    await renderLoaded();

    expectHint(`Der Termin hat sich geändert (${name}). Bitte prüfe ihn vor dem Senden.`);
  });

  it('lädt nach dem Sync-Ende neu, ohne zu senden', async () => {
    mockListEvents.mockResolvedValue([PASSED]);
    const { sync } = await renderLoaded();
    mockListEvents.mockResolvedValue([{ ...PASSED, sequence: 3, location: 'Club XYZ' }]);

    await sync();

    expect(screen.getByText('Ort: Club XYZ')).toBeInTheDocument();
    expectHint(HINT_ORT);
    expect(mockSendEventInvitation).not.toHaveBeenCalled();
  });

  it('gescheitertes Nachladen nach dem Sync lässt die geladene Zeile stehen', async () => {
    mockListEvents.mockResolvedValue([NEWER]);
    const { sync } = await renderLoaded();
    mockListEvents.mockRejectedValue('weg');

    await sync();

    expect(showApiError).toHaveBeenCalledWith('weg', LOAD_FAILED);
    expect(screen.getByText('Ort: Club XYZ')).toBeInTheDocument();
    fireEvent.click(sendButton());
    await flush();
    expect(mockSendEventInvitation).toHaveBeenCalledWith(7, 3);
  });

  it('eine überholte Antwort wird verworfen', async () => {
    let late!: (rows: BandEvent[]) => void;
    mockListEvents.mockReturnValueOnce(
      new Promise<BandEvent[]>((resolve) => {
        late = resolve;
      }),
    );
    mockListEvents.mockResolvedValue([NEWER]);
    const { sync } = await renderLoaded();
    expect(screen.getByText('Lade...')).toBeInTheDocument();

    await sync();
    await act(async () => {
      late([PASSED]);
      await Promise.resolve();
    });
    await flush();

    expect(screen.getByText('Ort: Club XYZ')).toBeInTheDocument();
    expect(screen.queryByText('Lade...')).not.toBeInTheDocument();
  });

  it('Sync-Ende während des Versands: Fortschritt und Sperre bleiben', async () => {
    const { sync } = await renderLoaded();
    fireEvent.click(sendButton());
    await flush();
    emit({ current: 1, total: 3, member_name: 'Anna' });

    await sync();

    expect(screen.queryByText('Lade...')).not.toBeInTheDocument();
    expect(screen.getByText(/1\/3 gesendet/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Sende...' })).toBeDisabled();
  });

  it('Laden gescheitert: Fehlermeldung, übergebenes Objekt, dessen Sequenz', async () => {
    mockListEvents.mockRejectedValue('weg');
    await renderLoaded();

    expect(showApiError).toHaveBeenCalledWith('weg', LOAD_FAILED);
    expect(screen.getByText('Ort: Proberaum')).toBeInTheDocument();
    fireEvent.click(sendButton());
    await flush();
    expect(mockSendEventInvitation).toHaveBeenCalledWith(7, 2);
  });

  // Das Backend lehnt die Konfliktprüfung für einen gelöschten Termin ab (`fetch_one`).
  it('Termin gelöscht: Meldung statt Angaben, „Senden“ gesperrt', async () => {
    mockListEvents.mockResolvedValue([{ ...PASSED, uid: 'neu-vergeben' }]);
    mockCheckSendConflicts.mockRejectedValue('Query returned no rows');
    await renderLoaded();

    expect(
      screen.getByText('Diesen Termin gibt es nicht mehr.', { selector: 'p' }),
    ).toBeInTheDocument();
    expect(screen.queryByText(PASSED.title)).not.toBeInTheDocument();
    expect(sendButton()).toBeDisabled();
    expect(showApiError).not.toHaveBeenCalled();
  });

  it('Termin abgesagt: Meldung, „Senden“ gesperrt', async () => {
    mockListEvents.mockResolvedValue([{ ...PASSED, sequence: 3, status: 'CANCELLED' }]);
    await renderLoaded();

    expect(
      screen.getByText('Der Termin wurde inzwischen abgesagt.', { selector: 'p' }),
    ).toBeInTheDocument();
    expect(screen.queryByText(/Bitte prüfe ihn vor dem Senden/)).not.toBeInTheDocument();
    expect(sendButton()).toBeDisabled();
  });
});

// D-39: Bei `stale` sind alle Zähler 0. Das darf weder „Keine Empfänger“ heißen noch schließen.
const STALE: SendResult = { succeeded: 0, failed: 0, skipped: 0, errors: [], stale: true };
const DONE: SendResult = { succeeded: 1, failed: 0, skipped: 0, errors: [] };
const NOT_SENT = 'Nicht gesendet: Der Termin wurde inzwischen geändert.';
const OPEN_AGAIN = `${NOT_SENT} Öffne ihn und sende ihn erneut.`;

async function clickSend() {
  fireEvent.click(sendButton());
  await flush();
}

async function answer(result: SendResult) {
  await finishSend(result);
  await flush();
}

describe('SendDialog veralteter Stand (D-39)', () => {
  beforeEach(() => {
    mockListEvents.mockResolvedValue([PASSED]);
  });

  it('sendet nicht, bleibt offen, zeigt den neuen Stand und verlangt einen neuen Klick', async () => {
    const { onSent, onOpenChange } = await renderLoaded();
    await clickSend();
    mockListEvents.mockResolvedValue([NEWER]);

    await answer(STALE);

    expect(toast.info).not.toHaveBeenCalled();
    expect(onSent).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByText('Ort: Club XYZ')).toBeInTheDocument();
    expectHint(HINT_ZEIT_ORT);
    expect(mockSendEventInvitation).toHaveBeenCalledTimes(1);
    expect(sendButton()).toBeEnabled();

    await clickSend();
    expect(mockSendEventInvitation).toHaveBeenLastCalledWith(7, 3);
    await answer(DONE);
    expect(onSent).toHaveBeenCalledOnce();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it.each([
    ['abgesagt', [{ ...PASSED, sequence: 3, status: 'CANCELLED' }], /wurde inzwischen abgesagt/],
    ['gelöscht', [], /gibt es nicht mehr/],
  ])(
    'zwischen Laden und Klick %s: Fehler, danach neuer Stand und gesperrt',
    async (_n, rows, text) => {
      const { onSent, onOpenChange } = await renderLoaded();
      mockSendEventInvitation.mockRejectedValue('abgelehnt');
      mockListEvents.mockResolvedValue(rows);

      await clickSend();

      expect(toast.error).toHaveBeenCalledWith('Versand fehlgeschlagen: abgelehnt', {
        duration: Infinity,
      });
      expect(screen.getByText(text, { selector: 'p' })).toBeInTheDocument();
      expect(sendButton()).toBeDisabled();
      expect(onSent).not.toHaveBeenCalled();
      expect(onOpenChange).not.toHaveBeenCalled();
    },
  );

  it('Nachladen gescheitert: gesperrt, bis „Neu laden“ gelingt', async () => {
    await renderLoaded();
    await clickSend();
    mockListEvents.mockRejectedValue('weg');
    await answer(STALE);

    expect(screen.getByText(NOT_SENT, { selector: 'p' })).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent(NOT_SENT);
    expect(sendButton()).toBeDisabled();

    fireEvent.click(screen.getByRole('button', { name: 'Neu laden' }));
    await flush();
    expect(sendButton()).toBeDisabled();

    mockListEvents.mockResolvedValue([NEWER]);
    fireEvent.click(screen.getByRole('button', { name: 'Neu laden' }));
    await flush();

    expect(screen.queryByText(NOT_SENT, { selector: 'p' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Neu laden' })).not.toBeInTheDocument();
    expectHint(HINT_ZEIT_ORT);
    await clickSend();
    expect(mockSendEventInvitation).toHaveBeenLastCalledWith(7, 3);
  });

  it('die Sperre bleibt, wenn ein Sync das Nachladen überholt und selbst scheitert', async () => {
    const { sync } = await renderLoaded();
    await clickSend();
    mockListEvents.mockReturnValueOnce(new Promise<BandEvent[]>(() => undefined));
    await answer(STALE);
    expect(sendButton()).toBeDisabled();
    mockListEvents.mockRejectedValue('weg');

    await sync();

    expect(screen.getByRole('button', { name: 'Neu laden' })).toBeInTheDocument();
    expect(sendButton()).toBeDisabled();
  });

  /** Erster Versand zu `PASSED` scheitert teilweise; liefert die Aktion der stehenden Meldung. */
  async function partialThenRetry() {
    const view = await renderLoaded();
    await clickSend();
    await answer({ succeeded: 1, failed: 1, skipped: 0, errors: ['Postfach voll'] });
    const options = vi.mocked(toast.warning).mock.calls[0]?.[1] as unknown as {
      action: { onClick: () => void };
    };
    vi.mocked(toast.warning).mockClear();
    view.onSent.mockClear();
    view.onOpenChange.mockClear();
    const retry = async () => {
      await act(async () => {
        options.action.onClick();
        await Promise.resolve();
      });
      await flush();
    };
    return { ...view, retry };
  }

  const OTHER: BandEvent = { ...PASSED, id: 9, uid: 'anderer', title: 'Anderer Termin' };

  it('„Erneut senden“, Dialog für einen anderen Termin offen: der bleibt unberührt', async () => {
    const { retry, show, onSent } = await partialThenRetry();
    mockListEvents.mockResolvedValue([OTHER]);
    show(OTHER, false);
    show(OTHER);
    await flush();
    const reads = mockListEvents.mock.calls.length;

    await retry();

    expect(mockSendEventInvitation).toHaveBeenLastCalledWith(7, 2);
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
    expect(sendButton()).toBeEnabled();

    await answer(STALE);

    expect(toast.warning).toHaveBeenCalledWith(OPEN_AGAIN, { duration: Infinity });
    expect(toast.info).not.toHaveBeenCalled();
    expect(onSent).not.toHaveBeenCalled();
    expect(mockListEvents).toHaveBeenCalledTimes(reads);
    expect(screen.getByRole('status')).toBeEmptyDOMElement();
    expect(screen.queryByText(/hat sich geändert/)).not.toBeInTheDocument();
    expect(screen.getByText('Anderer Termin')).toBeInTheDocument();
    expect(sendButton()).toBeEnabled();
  });

  it('„Erneut senden“ bei geschlossenem Dialog: nur die Meldung', async () => {
    const { retry, show, onSent } = await partialThenRetry();
    show(PASSED, false);

    await retry();
    await answer(STALE);

    expect(toast.warning).toHaveBeenCalledWith(OPEN_AGAIN, { duration: Infinity });
    expect(toast.info).not.toHaveBeenCalled();
    expect(onSent).not.toHaveBeenCalled();
  });

  it('„Erneut senden“ am wieder geöffneten Dialog: der Hinweis nennt die Änderung seit dem Versand', async () => {
    const { retry, show } = await partialThenRetry();
    mockListEvents.mockResolvedValue([NEWER]);
    show(NEWER, false);
    show(NEWER);
    await flush();
    expect(screen.queryByText(/hat sich geändert/)).not.toBeInTheDocument();

    await retry();
    await answer(STALE);

    expectHint(HINT_ZEIT_ORT);
  });
});

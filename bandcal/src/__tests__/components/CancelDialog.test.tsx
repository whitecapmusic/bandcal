import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { toast } from 'sonner';
import { CancelDialog } from '@/components/events/CancelDialog';
import { EventModalDialogs } from '@/components/events/EventModalDialogs';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import { showApiError } from '@/lib/errors';
import type { BandEvent, EventSendStatus, SendProgress, SendResult, Settings } from '@/lib/api';

// MAIL-10 / MAIL-06: CancelDialog ignoriert send_progress fremder Termine und
// meldet keine "0/0 Absagen gesendet" mehr (UI-SPEC S4).
// EVT-06: Variantenmatrix V1a/V1b/V2/V3, Modus "Nur Mail", Fehlerpfad (D-09).

const mockSendEventCancel = vi.fn();
const mockUpdateEventStatus = vi.fn();
const mockListEvents = vi.fn();
const mockListen = vi.fn();

// Einstellungen pro Test steuerbar (Variante hängt an SMTP/Sync/Typ).
const settingsHolder = vi.hoisted(() => ({ current: null as unknown }));

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: settingsHolder.current,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));

// SendDialog ist hier nicht Gegenstand (EventModalDialogs rendert ihn bei isEdit).
vi.mock('@/components/events/SendDialog', () => ({ SendDialog: () => null }));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: unknown[]) => mockListen(...args) as Promise<() => void>,
}));

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      sendEventCancel: (...args: unknown[]) => mockSendEventCancel(...args) as Promise<unknown>,
      updateEventStatus: (...args: unknown[]) => mockUpdateEventStatus(...args) as Promise<unknown>,
      listEvents: (...args: unknown[]) => mockListEvents(...args) as Promise<unknown>,
    },
  };
});

const EVENT: BandEvent = { ...mockEvent, id: 7, event_type: 'Probe', status: 'CONFIRMED' };

let progressHandler: ((ev: { payload: SendProgress }) => void) | null = null;
let resolveCancel: ((r: SendResult) => void) | null = null;

function emit(payload: Partial<SendProgress>) {
  act(() => {
    progressHandler?.({
      payload: { event_id: 7, current: 0, total: 0, member_name: '', success: true, ...payload },
    });
  });
}

async function renderAndStartCancel() {
  const onCancelled = vi.fn();
  render(<CancelDialog open onOpenChange={vi.fn()} event={EVENT} onCancelled={onCancelled} />);
  fireEvent.click(screen.getByRole('button', { name: 'Absagen und E-Mail senden' }));
  await waitFor(() => expect(progressHandler).not.toBeNull());
  return { onCancelled };
}

async function finishCancel(result: SendResult) {
  await act(async () => {
    resolveCancel?.(result);
    await Promise.resolve();
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  settingsHolder.current = { ...mockSettings };
  mockUpdateEventStatus.mockResolvedValue(undefined);
  mockListEvents.mockResolvedValue([EVENT]);
  progressHandler = null;
  resolveCancel = null;
  mockListen.mockImplementation((_name: string, cb: typeof progressHandler) => {
    progressHandler = cb;
    return Promise.resolve(vi.fn());
  });
  mockSendEventCancel.mockImplementation(
    () =>
      new Promise<SendResult>((resolve) => {
        resolveCancel = resolve;
      }),
  );
});

describe('CancelDialog MAIL-10 event filter', () => {
  it('shows "Wird vorbereitet…" and ignores foreign-event progress', async () => {
    await renderAndStartCancel();
    expect(screen.getByText('Wird vorbereitet…')).toBeInTheDocument();
    expect(screen.queryByText(/0\/0 gesendet/)).not.toBeInTheDocument();

    emit({ event_id: 99, current: 2, total: 5, member_name: 'Fremd' });
    expect(screen.queryByText(/2\/5 gesendet/)).not.toBeInTheDocument();
    expect(screen.getByText('Wird vorbereitet…')).toBeInTheDocument();

    emit({ event_id: 7, current: 1, total: 2, member_name: 'Anna' });
    expect(screen.getByText(/1\/2 gesendet/)).toBeInTheDocument();

    await finishCancel({ succeeded: 2, failed: 0, skipped: 0, errors: [] });
  });
});

describe('CancelDialog 0/0 result (UI-SPEC S4)', () => {
  it('succeeded 0 and failed 0 -> info toast instead of "0/0 Absagen gesendet"', async () => {
    const { onCancelled } = await renderAndStartCancel();
    await finishCancel({ succeeded: 0, failed: 0, skipped: 2, errors: [] });
    expect(toast.info).toHaveBeenCalledWith('Termin abgesagt. Es war keine Absage-E-Mail nötig.', {
      duration: 4000,
    });
    expect(toast.success).not.toHaveBeenCalled();
    expect(onCancelled).toHaveBeenCalledTimes(1);
  });

  // [IN-01] Im Modus mailOnly war der Termin schon abgesagt: der 0/0-Toast darf
  // nie „Termin abgesagt.“ behaupten, und „alle haben sie erhalten“ nur bei skipped > 0.
  it('mailOnly 0/0 with skipped > 0 -> "bereits erhalten", never "Termin abgesagt."', async () => {
    const { onCancelled } = renderDialog({ event: { ...EVENT, status: 'CANCELLED' } });
    fireEvent.click(screen.getByRole('button', { name: 'Absage senden' }));
    await waitFor(() => expect(mockSendEventCancel).toHaveBeenCalled());
    await finishCancel({ succeeded: 0, failed: 0, skipped: 2, errors: [] });
    expect(toast.info).toHaveBeenCalledTimes(1);
    expect(toast.info).toHaveBeenCalledWith(
      'Alle eingeladenen Mitglieder haben die Absage bereits erhalten.',
      { duration: 4000 },
    );
    expect(toast.info).not.toHaveBeenCalledWith(
      expect.stringContaining('Termin abgesagt'),
      expect.anything(),
    );
    expect(onCancelled).toHaveBeenCalledTimes(1);
  });

  it('mailOnly 0/0 with skipped 0 -> "keine Absage-E-Mail nötig", no claim that someone already got it', async () => {
    renderDialog({ event: { ...EVENT, status: 'CANCELLED' } });
    fireEvent.click(screen.getByRole('button', { name: 'Absage senden' }));
    await waitFor(() => expect(mockSendEventCancel).toHaveBeenCalled());
    await finishCancel({ succeeded: 0, failed: 0, skipped: 0, errors: [] });
    expect(toast.info).toHaveBeenCalledTimes(1);
    expect(toast.info).toHaveBeenCalledWith('Es war keine Absage-E-Mail nötig.', {
      duration: 4000,
    });
    expect(toast.info).not.toHaveBeenCalledWith(
      expect.stringContaining('bereits erhalten'),
      expect.anything(),
    );
  });

  it('succeeded > 0 keeps the counter toast', async () => {
    await renderAndStartCancel();
    await finishCancel({ succeeded: 2, failed: 0, skipped: 0, errors: [] });
    expect(toast.success).toHaveBeenCalledWith('2/2 Absagen gesendet', { duration: 4000 });
    expect(toast.info).not.toHaveBeenCalled();
  });
});

// ---------------------------------------------------------------------------
// EVT-06: Variantenmatrix (UI-SPEC S4). Jede Variante prüft ihren eigenen Text
// und ihre Schaltflächen, nicht nur "irgendein Dialog erscheint".
// ---------------------------------------------------------------------------

const SENT: EventSendStatus = {
  last_sent_at: '2026-01-01T10:00:00.000Z',
  has_pending_update: false,
  has_sent_request: true,
  has_current_recipient: false,
  has_pending_member: false,
  method: 'REQUEST',
  recipients: [
    {
      member_id: 1,
      member_name: 'Anna',
      status: 'sent',
      sent_at: '2026-01-01T10:00:00.000Z',
      error: null,
    },
  ],
};
const NOT_SENT: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
  method: null,
  recipients: [
    { member_id: 1, member_name: 'Anna', status: 'ausstehend', sent_at: null, error: null },
  ],
};

// Termin abgesagt, Einladung ging, Absage steht noch aus (Sequenz > höchste gesendete).
const CANCEL_OWED: EventSendStatus = { ...SENT, has_pending_update: true };
// Absage für die aktuelle Sequenz bereits gesendet (zuletzt gesendet = CANCEL, nichts offen).
const CANCEL_SENT: EventSendStatus = { ...SENT, method: 'CANCEL', has_pending_update: false };

const CATCH_UP_SETTINGS: Partial<Settings> = {
  smtp_host: 'smtp.testband.de',
  auto_send_mail_on_sync: 1,
  caldav_connected: 1,
  enabled_event_types: 'gig, Probe',
};

interface RenderOpts {
  event?: BandEvent;
  sendStatus?: EventSendStatus;
  eventMemberIds?: number[];
  settings?: Partial<Settings> | null;
}

function renderDialog(opts: RenderOpts = {}) {
  if (opts.settings === null) settingsHolder.current = null;
  else if (opts.settings) settingsHolder.current = { ...mockSettings, ...opts.settings };
  const onCancelled = vi.fn();
  const onOpenChange = vi.fn();
  render(
    <CancelDialog
      open
      onOpenChange={onOpenChange}
      event={opts.event ?? EVENT}
      onCancelled={onCancelled}
      sendStatus={opts.sendStatus}
      eventMemberIds={opts.eventMemberIds}
    />,
  );
  return { onCancelled, onOpenChange };
}

const SYNC_TEXT = /geht erst beim nächsten „Synchronisieren & E-Mails senden“/;
const NO_SYNC_TEXT = /auch nicht beim Sync/;
// [WR-02] „unbekannt“: weder Zusage noch Verneinung des Sync-Mailwegs.
const NEUTRAL_TEXT = /lässt sich gerade nicht feststellen/;
const NO_SYNC_MAILONLY = /Beim Sync wird sie nicht verschickt/;

/** Zusage oder Verneinung des Sync-Wegs darf bei „unbekannt“ nirgends stehen. */
function expectNeutral() {
  expect(screen.getByText(NEUTRAL_TEXT)).toBeInTheDocument();
  expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
  expect(screen.queryByText(NO_SYNC_TEXT)).not.toBeInTheDocument();
  expect(screen.queryByText(NO_SYNC_MAILONLY)).not.toBeInTheDocument();
}
const btn = (name: string) => screen.queryByRole('button', { name });

describe('CancelDialog variants (EVT-06)', () => {
  it('V1a: invited, SMTP, sync catch-up path -> 3 stacked buttons, sync wording, reason field', () => {
    renderDialog({ sendStatus: SENT, eventMemberIds: [1], settings: CATCH_UP_SETTINGS });
    expect(screen.getByText('Termin absagen?')).toBeInTheDocument();
    expect(
      screen.getByText(
        '„Bandprobe“ wird auf „Abgesagt“ gesetzt. Das lässt sich nicht rückgängig machen.',
      ),
    ).toBeInTheDocument();
    expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(NO_SYNC_TEXT)).not.toBeInTheDocument();
    expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
    expect(btn('Absagen, E-Mail jetzt nicht')).toBeInTheDocument();
    expect(btn('Termin behalten')).toBeInTheDocument();
    expect(btn('Termin absagen')).not.toBeInTheDocument();
    expect(screen.getByLabelText(/Absagegrund/)).toBeInTheDocument();
  });

  it('V1b: invited, SMTP, no sync catch-up path -> 3 buttons, "auch nicht beim Sync"', () => {
    renderDialog({ sendStatus: SENT, eventMemberIds: [1] }); // caldav_connected 0
    expect(screen.getByText(NO_SYNC_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
    expect(btn('Absagen, E-Mail jetzt nicht')).toBeInTheDocument();
    expect(btn('Termin behalten')).toBeInTheDocument();
    expect(screen.getByLabelText(/Absagegrund/)).toBeInTheDocument();
  });

  it.each([
    ['no members', { eventMemberIds: [] as number[] }, {}],
    ['event type not enabled', { eventMemberIds: [1] }, { enabled_event_types: 'gig' }],
    ['auto-send off', { eventMemberIds: [1] }, { auto_send_mail_on_sync: 0 }],
    ['CalDAV not connected', { eventMemberIds: [1] }, { caldav_connected: 0 }],
  ])(
    'catch-up path needs every condition (%s) -> V1b wording, never a sync promise',
    (_name, props, over) => {
      renderDialog({ sendStatus: SENT, settings: { ...CATCH_UP_SETTINGS, ...over }, ...props });
      expect(screen.getByText(NO_SYNC_TEXT)).toBeInTheDocument();
      expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    },
  );

  it('unknown inputs neither promise nor deny: sendStatus and settings unknown -> V1 buttons, neutral text', () => {
    renderDialog({ settings: null, eventMemberIds: [1] });
    expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
    expect(btn('Absagen, E-Mail jetzt nicht')).toBeInTheDocument();
    expectNeutral();
  });

  // [T-05-33] Bei unbekannten Einstellungen ist offen, ob SMTP eingerichtet ist:
  // der Dialog darf den Versand nicht als „sofort“ zusagen.
  it.each([
    ['VU (members [1])', [1]],
    ['V1b (members [])', []],
  ])('settings unknown, %s -> no "sofort" promise, conditional wording instead', (_n, members) => {
    renderDialog({ settings: null, eventMemberIds: members });
    const describedBy = screen.getByRole('alertdialog').getAttribute('aria-describedby');
    const description = document.getElementById(describedBy!);
    expect(description).not.toHaveTextContent(/sofort/);
    expect(description).toHaveTextContent(/sofern der E-Mail-Versand eingerichtet ist/);
    expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
    if (members.length === 0) expect(screen.getByText(NO_SYNC_TEXT)).toBeInTheDocument();
  });

  // [WR-02] Unbekannt (undefined) ist nicht „leer“ ([]): Bei unbekannten Mitgliedern
  // darf der Dialog den Sync-Weg nicht verneinen, obwohl der Termin Mitglieder haben kann.
  describe('WR-02 unknown vs. known-empty/known-false', () => {
    it('members unknown (all else known, catch-up on) -> neutral, no denial, no promise', () => {
      renderDialog({ sendStatus: SENT, settings: CATCH_UP_SETTINGS, eventMemberIds: undefined });
      expectNeutral();
      expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
      expect(screen.getByLabelText(/Absagegrund/)).toBeInTheDocument();
    });

    it('members known empty ([]) -> still the V1b denial', () => {
      renderDialog({ sendStatus: SENT, settings: CATCH_UP_SETTINGS, eventMemberIds: [] });
      expect(screen.getByText(NO_SYNC_TEXT)).toBeInTheDocument();
      expect(screen.queryByText(NEUTRAL_TEXT)).not.toBeInTheDocument();
    });

    it('cancel mode, sendStatus unknown (catch-up on, members known) -> no sync promise', () => {
      renderDialog({ settings: CATCH_UP_SETTINGS, eventMemberIds: [1] });
      expectNeutral();
      expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
    });

    it('a known missing condition denies even while members are unknown (no CalDAV)', () => {
      renderDialog({
        sendStatus: SENT,
        settings: { ...CATCH_UP_SETTINGS, caldav_connected: 0 },
        eventMemberIds: undefined,
      });
      expect(screen.getByText(NO_SYNC_TEXT)).toBeInTheDocument();
      expect(screen.queryByText(NEUTRAL_TEXT)).not.toBeInTheDocument();
    });

    it('known inputs keep today variants: V1a with everything known', () => {
      renderDialog({ sendStatus: SENT, settings: CATCH_UP_SETTINGS, eventMemberIds: [1] });
      expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
      expect(screen.queryByText(NEUTRAL_TEXT)).not.toBeInTheDocument();
    });

    it('mailOnly: cancel owed but members unknown -> neutral', () => {
      renderDialog({
        event: { ...EVENT, status: 'CANCELLED' },
        sendStatus: CANCEL_OWED,
        settings: CATCH_UP_SETTINGS,
        eventMemberIds: undefined,
      });
      expectNeutral();
      expect(btn('Absage senden')).toBeInTheDocument();
    });
  });

  // [WR-01] „Eingeladen“ kommt aus has_sent_request (irgendein Mitglied, gesendeter
  // REQUEST), nicht aus der Empfängerliste (nur aktuelle aktive Zugewiesene, letzte Zeile).
  describe('WR-01 invited comes from has_sent_request, not from the recipient list', () => {
    const PENDING_ONLY: EventSendStatus['recipients'] = [
      { member_id: 2, member_name: 'Bert', status: 'ausstehend', sent_at: null, error: null },
    ];

    it('invited member was removed/deactivated (only never-invited assignee listed) -> not V3', () => {
      renderDialog({
        sendStatus: { ...NOT_SENT, has_sent_request: true, recipients: PENDING_ONLY },
        settings: CATCH_UP_SETTINGS,
        eventMemberIds: [2],
      });
      expect(screen.queryByText(/noch keine Einladung versendet/)).not.toBeInTheDocument();
      expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
      expect(btn('Termin absagen')).not.toBeInTheDocument();
      // der Sync sendet die Absage an den Entfernten tatsächlich: Zusage stimmt
      expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
    });

    it('latest row of the invited member is a failed update after an earlier success -> not V3', () => {
      renderDialog({
        sendStatus: {
          ...SENT,
          has_sent_request: true,
          recipients: [
            {
              member_id: 1,
              member_name: 'Anna',
              status: 'failed',
              sent_at: '2026-01-02T10:00:00.000Z',
              error: 'SMTP',
            },
          ],
        },
      });
      expect(screen.queryByText(/noch keine Einladung versendet/)).not.toBeInTheDocument();
      expect(btn('Absagen und E-Mail senden')).toBeInTheDocument();
    });

    it('never invited (has_sent_request false) -> V3', () => {
      renderDialog({ sendStatus: NOT_SENT });
      expect(screen.getByText(/noch keine Einladung versendet/)).toBeInTheDocument();
      expect(btn('Absagen und E-Mail senden')).not.toBeInTheDocument();
    });

    it('the backend flag wins over a recipient list that shows a sent row', () => {
      renderDialog({ sendStatus: { ...SENT, has_sent_request: false } });
      expect(screen.getByText(/noch keine Einladung versendet/)).toBeInTheDocument();
      expect(btn('Termin absagen')).toBeInTheDocument();
    });

    it('mailOnly: invited member removed, cancel owed -> sync promise (the sync does send)', () => {
      renderDialog({
        event: { ...EVENT, status: 'CANCELLED' },
        sendStatus: {
          ...NOT_SENT,
          has_sent_request: true,
          has_pending_update: true,
          recipients: PENDING_ONLY,
        },
        settings: CATCH_UP_SETTINGS,
        eventMemberIds: [2],
      });
      expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
    });
  });

  it('V2: invited but SMTP host empty -> 2 buttons, V2 text, no reason field', () => {
    renderDialog({ sendStatus: SENT, settings: { smtp_host: '  ' } });
    expect(
      screen.getByText(
        'Der E-Mail-Versand ist nicht eingerichtet. Die Mitglieder erhalten deshalb keine Absage per E-Mail.',
      ),
    ).toBeInTheDocument();
    expect(btn('Termin behalten')).toBeInTheDocument();
    expect(btn('Termin absagen')).toBeInTheDocument();
    expect(btn('Absagen und E-Mail senden')).not.toBeInTheDocument();
    expect(btn('Absagen, E-Mail jetzt nicht')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/Absagegrund/)).not.toBeInTheDocument();
  });

  it('V3: no recipient with status sent -> 2 buttons, V3 text, no reason field', () => {
    renderDialog({ sendStatus: NOT_SENT });
    expect(
      screen.getByText(
        'Für diesen Termin wurde noch keine Einladung versendet. Es geht deshalb keine Absage-E-Mail raus.',
      ),
    ).toBeInTheDocument();
    expect(btn('Termin behalten')).toBeInTheDocument();
    expect(btn('Termin absagen')).toBeInTheDocument();
    expect(btn('Absagen und E-Mail senden')).not.toBeInTheDocument();
    expect(screen.queryByLabelText(/Absagegrund/)).not.toBeInTheDocument();
  });

  it('mailOnly (event already CANCELLED): own title, description, buttons, reason field, no old du-sentence', () => {
    renderDialog({
      event: { ...EVENT, status: 'CANCELLED' },
      sendStatus: CANCEL_OWED,
      settings: CATCH_UP_SETTINGS,
      eventMemberIds: [1],
    });
    expect(screen.getByText('Absage-E-Mail senden')).toBeInTheDocument();
    expect(screen.queryByText('Termin absagen?')).not.toBeInTheDocument();
    expect(screen.getByText(/„Bandprobe“ ist bereits abgesagt\./)).toBeInTheDocument();
    expect(
      screen.getByText(
        /„Jetzt nicht“ lässt die Absage-E-Mail ausstehend\. Sie geht erst beim nächsten/,
      ),
    ).toBeInTheDocument();
    expect(btn('Jetzt nicht')).toBeInTheDocument();
    expect(btn('Absage senden')).toBeInTheDocument();
    expect(btn('Termin behalten')).not.toBeInTheDocument();
    expect(btn('Absagen, E-Mail jetzt nicht')).not.toBeInTheDocument();
    expect(screen.getByLabelText(/Absagegrund/)).toBeInTheDocument();
    expect(screen.queryByText(/Möchtest du/)).not.toBeInTheDocument();
  });

  it('mailOnly without catch-up path uses the V1b paragraph', () => {
    renderDialog({ event: { ...EVENT, status: 'CANCELLED' } });
    expect(screen.getByText(/Beim Sync wird sie nicht verschickt/)).toBeInTheDocument();
  });

  // [Gap-Fix wave-4] Der Sync holt eine Absage nur nach, wenn eine Einladung ging
  // UND für die aktuelle Sequenz noch keine Absage (sync.rs). Alles andere darf
  // der mailOnly-Text nicht versprechen, auch wenn alle Einstellungen passen.
  describe('mailOnly sync promise follows what the sync really sends', () => {
    const CANCELLED = { ...EVENT, status: 'CANCELLED' as const };
    const ALL_SETTINGS = { settings: CATCH_UP_SETTINGS, eventMemberIds: [1] };

    it('never invited (nothing sent, no pending update) -> no promise', () => {
      renderDialog({ event: CANCELLED, sendStatus: NOT_SENT, ...ALL_SETTINGS });
      expect(screen.getByText(/Beim Sync wird sie nicht verschickt/)).toBeInTheDocument();
      expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    });

    it('cancel already sent for the current sequence (no pending update) -> no promise', () => {
      renderDialog({ event: CANCELLED, sendStatus: CANCEL_SENT, ...ALL_SETTINGS });
      expect(screen.getByText(/Beim Sync wird sie nicht verschickt/)).toBeInTheDocument();
      expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    });

    it('sendStatus unknown -> neither promise nor denial', () => {
      renderDialog({ event: CANCELLED, ...ALL_SETTINGS });
      expectNeutral();
    });

    it('invited, cancel still owed, catch-up settings -> promise shown', () => {
      renderDialog({ event: CANCELLED, sendStatus: CANCEL_OWED, ...ALL_SETTINGS });
      expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
      expect(screen.queryByText(/Beim Sync wird sie nicht verschickt/)).not.toBeInTheDocument();
    });

    it('invited, cancel owed, but catch-up settings missing -> no promise', () => {
      renderDialog({
        event: CANCELLED,
        sendStatus: CANCEL_OWED,
        eventMemberIds: [1],
        settings: { ...CATCH_UP_SETTINGS, caldav_connected: 0 },
      });
      expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    });
  });

  it('mailOnly: "Absage senden" calls only sendEventCancel and shows "Sende…" while running', async () => {
    const { onCancelled } = renderDialog({ event: { ...EVENT, status: 'CANCELLED' } });
    fireEvent.click(screen.getByRole('button', { name: 'Absage senden' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Sende…' })).toBeDisabled());
    expect(mockSendEventCancel).toHaveBeenCalledWith(7, undefined);
    expect(mockUpdateEventStatus).not.toHaveBeenCalled();
    await finishCancel({ succeeded: 1, failed: 0, skipped: 0, errors: [] });
    expect(onCancelled).toHaveBeenCalledTimes(1);
  });

  it('info box sits inside the dialog description (screen readers hear the mail consequence first)', () => {
    renderDialog({ sendStatus: SENT });
    const dialog = screen.getByRole('alertdialog');
    const describedBy = dialog.getAttribute('aria-describedby');
    expect(describedBy).toBeTruthy();
    const description = document.getElementById(describedBy!);
    expect(description).toHaveTextContent(/verschickt die Absage sofort/);
    expect(description).toHaveTextContent(/Das lässt sich nicht rückgängig machen/);
  });

  it('"Absagen, E-Mail jetzt nicht" sets the status only: no mail, success toast, close', async () => {
    const { onCancelled, onOpenChange } = renderDialog({ sendStatus: SENT });
    fireEvent.click(screen.getByRole('button', { name: 'Absagen, E-Mail jetzt nicht' }));
    await waitFor(() => expect(onCancelled).toHaveBeenCalledTimes(1));
    expect(mockUpdateEventStatus).toHaveBeenCalledWith(7, 'CANCELLED');
    expect(mockSendEventCancel).not.toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalledWith('Termin abgesagt.', { duration: 4000 });
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('V2/V3 "Termin absagen" calls only updateEventStatus', async () => {
    const { onCancelled } = renderDialog({ sendStatus: NOT_SENT });
    fireEvent.click(screen.getByRole('button', { name: 'Termin absagen' }));
    await waitFor(() => expect(onCancelled).toHaveBeenCalledTimes(1));
    expect(mockUpdateEventStatus).toHaveBeenCalledWith(7, 'CANCELLED');
    expect(mockSendEventCancel).not.toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalledWith('Termin abgesagt.', { duration: 4000 });
  });

  it('no-mail path error: showApiError, dialog stays open, no success reported', async () => {
    mockUpdateEventStatus.mockRejectedValue('Datenbank gesperrt');
    const { onCancelled, onOpenChange } = renderDialog({ sendStatus: SENT });
    fireEvent.click(screen.getByRole('button', { name: 'Absagen, E-Mail jetzt nicht' }));
    await waitFor(() =>
      expect(showApiError).toHaveBeenCalledWith(
        'Datenbank gesperrt',
        'Termin konnte nicht abgesagt werden',
      ),
    );
    expect(onCancelled).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
    expect(screen.getByText('Termin absagen?')).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Absagen, E-Mail jetzt nicht' })).toBeEnabled(),
    );
  });

  it('initial focus is on the harmless button (Termin behalten / Jetzt nicht)', async () => {
    const { unmount } = render(
      <CancelDialog open onOpenChange={vi.fn()} event={EVENT} onCancelled={vi.fn()} />,
    );
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Termin behalten' })).toHaveFocus(),
    );
    unmount();
    render(
      <CancelDialog
        open
        onOpenChange={vi.fn()}
        event={{ ...EVENT, status: 'CANCELLED' }}
        onCancelled={vi.fn()}
      />,
    );
    await waitFor(() => expect(screen.getByRole('button', { name: 'Jetzt nicht' })).toHaveFocus());
  });
});

// Ein Sync ändert Sendestatus, Mitglieder und Einstellungen unter dem offenen Dialog und
// damit die Variante. React verwendet Knöpfe an gleicher Stelle wieder: Der fokussierte
// darf dabei nie zu einem werden, der Mail verschickt.
describe('CancelDialog: Variantenwechsel unter dem Fokus', () => {
  const sending = ['Absagen und E-Mail senden', 'Absage senden'];
  const withMail = {
    labels: ['Absagen und E-Mail senden', 'Absagen, E-Mail jetzt nicht', 'Termin behalten'],
    sendStatus: SENT,
    smtp_host: 'smtp.testband.de',
  };
  const noInvite = {
    labels: ['Termin behalten', 'Termin absagen'],
    sendStatus: NOT_SENT,
    smtp_host: 'smtp.testband.de',
  };
  const noSmtp = { labels: ['Termin behalten', 'Termin absagen'], sendStatus: SENT, smtp_host: '' };

  const cases = [
    ['V1 nach V3', withMail, noInvite],
    ['V3 nach V1', noInvite, withMail],
    ['V1 nach V2', withMail, noSmtp],
    ['V2 nach V1', noSmtp, withMail],
  ].flatMap(([name, from, to]) =>
    (from as typeof withMail).labels.map(
      (label) => [name, label, from, to] as [string, string, typeof withMail, typeof withMail],
    ),
  );

  it.each(cases)('%s, Fokus auf „%s“: Enter verschickt nichts', async (_, label, from, to) => {
    const user = userEvent.setup();
    const tree = (state: typeof withMail) => {
      settingsHolder.current = {
        ...mockSettings,
        ...CATCH_UP_SETTINGS,
        smtp_host: state.smtp_host,
      };
      return (
        <CancelDialog
          open
          onOpenChange={vi.fn()}
          event={EVENT}
          onCancelled={vi.fn()}
          sendStatus={state.sendStatus}
          eventMemberIds={[1]}
        />
      );
    };
    const { rerender } = render(tree(from));
    const button = screen.getByRole('button', { name: label });
    act(() => button.focus());

    rerender(tree(to));
    for (const name of to.labels) expect(btn(name)).toBeInTheDocument();
    // Radix hält den Fokus im Dialog; das läuft über einen MutationObserver.
    await act(() => Promise.resolve());

    expect(screen.getByRole('alertdialog').contains(document.activeElement)).toBe(true);
    expect(sending).not.toContain(document.activeElement?.textContent);
    await user.keyboard('{Enter}');
    expect(mockSendEventCancel).not.toHaveBeenCalled();
  });
});

describe('CancelDialog send failure (D-09)', () => {
  async function failSend(listEvents: () => Promise<BandEvent[]>) {
    mockListEvents.mockImplementation(listEvents);
    mockSendEventCancel.mockRejectedValue('SMTP-Host nicht erreichbar');
    const handlers = renderDialog({ sendStatus: SENT });
    fireEvent.click(screen.getByRole('button', { name: 'Absagen und E-Mail senden' }));
    await waitFor(() => expect(toast.error).toHaveBeenCalled());
    return handlers;
  }

  it('event still not CANCELLED -> "Der Termin wurde nicht abgesagt.", dialog stays open', async () => {
    const { onCancelled, onOpenChange } = await failSend(() => Promise.resolve([EVENT]));
    expect(toast.error).toHaveBeenCalledWith('Absage fehlgeschlagen: SMTP-Host nicht erreichbar', {
      description: 'Der Termin wurde nicht abgesagt.',
      duration: Infinity,
    });
    expect(onCancelled).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByText('Termin absagen?')).toBeInTheDocument();
  });

  it('event CANCELLED after the failure -> catch-up hint, list reload, dialog closes', async () => {
    const { onCancelled, onOpenChange } = await failSend(() =>
      Promise.resolve([{ ...EVENT, status: 'CANCELLED' as const }]),
    );
    expect(toast.error).toHaveBeenCalledWith('Absage fehlgeschlagen: SMTP-Host nicht erreichbar', {
      description:
        'Der Termin ist abgesagt. Die Absage-E-Mail lässt sich über „Absage senden“ am Termin nachholen.',
      duration: Infinity,
    });
    expect(onCancelled).toHaveBeenCalledTimes(1);
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('status cannot be re-read -> no claim about the status, dialog stays open', async () => {
    const { onCancelled, onOpenChange } = await failSend(() =>
      Promise.reject(new Error('offline')),
    );
    expect(toast.error).toHaveBeenCalledWith('Absage fehlgeschlagen: SMTP-Host nicht erreichbar', {
      duration: Infinity,
    });
    expect(onCancelled).not.toHaveBeenCalled();
    expect(onOpenChange).not.toHaveBeenCalled();
  });
});

// ---------------------------------------------------------------------------
// [Gap-Fix wave-4] Modal-Weg: EventModalDialogs muss Sendestatus und Mitglieder
// an den CancelDialog durchreichen, sonst zeigt er immer die V1b-Verneinung.
// ---------------------------------------------------------------------------

describe('EventModalDialogs passes sendStatus and eventMemberIds to CancelDialog', () => {
  function renderModalDialogs(props: {
    event: BandEvent;
    sendStatus?: EventSendStatus | null;
    eventMemberIds?: number[];
  }) {
    settingsHolder.current = { ...mockSettings, ...CATCH_UP_SETTINGS };
    render(
      <EventModalDialogs
        isEdit
        event={props.event}
        deleteConfirmOpen={false}
        onDeleteConfirmOpenChange={vi.fn()}
        onDelete={vi.fn().mockResolvedValue(undefined)}
        sendDialogOpen={false}
        onSendDialogOpenChange={vi.fn()}
        onSent={vi.fn()}
        cancelDialogOpen
        onCancelDialogOpenChange={vi.fn()}
        onCancelled={vi.fn()}
        sendStatus={props.sendStatus}
        eventMemberIds={props.eventMemberIds}
      />,
    );
  }

  it('cancel mode: invited + members known + catch-up settings -> sync wording, not the V1b negation', () => {
    renderModalDialogs({ event: EVENT, sendStatus: SENT, eventMemberIds: [1] });
    expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(NO_SYNC_TEXT)).not.toBeInTheDocument();
  });

  it('mailOnly: cancel owed + members known -> promise shown', () => {
    renderModalDialogs({
      event: { ...EVENT, status: 'CANCELLED' },
      sendStatus: CANCEL_OWED,
      eventMemberIds: [1],
    });
    expect(screen.getByText(SYNC_TEXT)).toBeInTheDocument();
  });

  it('never invited (V3) is recognised through the modal path', () => {
    renderModalDialogs({ event: EVENT, sendStatus: NOT_SENT, eventMemberIds: [1] });
    expect(screen.getByText(/noch keine Einladung versendet/)).toBeInTheDocument();
  });

  it('unknown sendStatus (null) and members -> neutral, neither promise nor denial', () => {
    renderModalDialogs({ event: EVENT, sendStatus: null });
    expectNeutral();
  });
});

const MAYBE =
  'Bert: Zeitüberschreitung beim Senden nach 60 Sekunden. Die E-Mail ist möglicherweise schon angekommen.';

// SEC-13 / D-23: Der Grund steht auch beim Teilerfolg im Toast.
describe('CancelDialog failed mails (SEC-13)', () => {
  it('partial success shows the first error and the number of further ones', async () => {
    await renderAndStartCancel();
    await finishCancel({
      succeeded: 1,
      failed: 2,
      skipped: 0,
      errors: [MAYBE, 'Cora: abgelehnt'],
    });
    expect(toast.warning).toHaveBeenCalledWith('1/3 Absagen gesendet, 2 fehlgeschlagen', {
      description: `${MAYBE} (und 1 weiterer Fehler)`,
      duration: Infinity,
    });
    expect(toast.success).not.toHaveBeenCalled();
  });
});

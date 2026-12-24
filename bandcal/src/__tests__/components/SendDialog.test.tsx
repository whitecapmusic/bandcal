import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { SendDialog } from '@/components/events/SendDialog';
import { mockEvent, mockSendStatus } from '@/__tests__/fixtures/fixtures';
import type { SendProgress, SendResult } from '@/lib/api';

// MAIL-10: send_progress ist ein globaler Tauri-Bus. Der Dialog darf nur auf
// Fortschritt seines eigenen Termins reagieren. Getestet wird die Naht: der
// echte Dialog mit echtem Listener-Callback und einem Event-Payload.

const mockCheckSendConflicts = vi.fn();
const mockGetEventSendStatus = vi.fn();
const mockSendEventInvitation = vi.fn();
const mockListen = vi.fn();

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

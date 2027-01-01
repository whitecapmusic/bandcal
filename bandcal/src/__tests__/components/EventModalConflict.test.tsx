import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, fireEvent, within } from '@testing-library/react';
import { toast } from 'sonner';
import { mockIPC } from '@tauri-apps/api/mocks';
import { EventModal } from '@/components/events/EventModal';
import { showApiError } from '@/lib/errors';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus, Member, UpdateEventOutcome } from '@/lib/api';

// D-14: die Naht EventModal -> useEventForm -> EventConflictDialog. Bei einem zwischenzeitlich
// geänderten Termin entscheidet der Nutzer, welcher Stand gilt.

const mockUpdateEvent = vi.fn();
const mockListEvents = vi.fn();
const mockGetEventMembers = vi.fn();

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/components/events/SendDialog', () => ({
  SendDialog: ({ open, event }: { open: boolean; event: BandEvent }) =>
    open ? <p>Sendedialog für {event.title}</p> : null,
}));
vi.mock('@/components/events/CancelDialog', () => ({ CancelDialog: () => null }));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(vi.fn()) }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

const secondMember: Member = { ...mockMember, id: 3, name: 'Tom Trommler', tags: null };

const NOT_SENT: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
  method: null,
  recipients: [],
};

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => Promise.resolve(mockSettings),
      listMembers: () => Promise.resolve([mockMember, secondMember]),
      checkConflicts: () => Promise.resolve([]),
      getEventSendStatus: () => Promise.resolve(NOT_SENT),
      updateEvent: (...args: unknown[]) => mockUpdateEvent(...args) as Promise<unknown>,
      listEvents: () => mockListEvents() as Promise<BandEvent[]>,
      getEventMembers: (...args: unknown[]) => mockGetEventMembers(...args) as Promise<number[]>,
    },
  };
});

const EVENT: BandEvent = { ...mockEvent, sequence: 3 };

/** Stand nach dem Sync. */
const FRESH: BandEvent = {
  ...EVENT,
  title: 'Aus dem Sync',
  start_at: '2026-03-16T18:00:00.000Z',
  end_at: '2026-03-16T20:00:00.000Z',
  sequence: 7,
  status: 'CONFIRMED',
};

const conflict = (sequence = 7, status: BandEvent['status'] = 'CONFIRMED'): UpdateEventOutcome => ({
  kind: 'conflict',
  sequence,
  status,
});

const GONE_TEXT =
  'Der Termin wurde inzwischen gelöscht. Deine Eingaben sind noch da, sie lassen sich hier aber nicht mehr speichern.';

const tick = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

async function renderModal() {
  const onOpenChange = vi.fn();
  const onSaved = vi.fn();
  const modal = (open: boolean, shown: BandEvent) => (
    <EventModal
      open={open}
      onOpenChange={onOpenChange}
      event={shown}
      eventMemberIds={[1]}
      onSaved={onSaved}
    />
  );
  const view = render(modal(true, EVENT));
  await tick();
  return {
    onOpenChange,
    onSaved,
    rerender: async (open: boolean, shown: BandEvent = EVENT) => {
      view.rerender(modal(open, shown));
      await tick();
    },
  };
}

const titleInput = () => screen.getByPlaceholderText('Titel eingeben');
const typeTitle = (value: string) => fireEvent.change(titleInput(), { target: { value } });
const button = (name: string) => screen.getByRole('button', { name });
const choice = () => screen.queryByRole('alertdialog');
/** Auch eine für Screenreader verdeckte Wahl zählt, `choice` sähe sie nicht. */
const staleChoice = () => screen.queryByText('Termin wurde geändert');

async function clickAndSettle(name: string) {
  fireEvent.click(button(name));
  await tick();
}

/** Argumente von `update_event`: Titel, Teilnehmer, Status und erwartete Sequenz. */
const sentCalls = () =>
  mockUpdateEvent.mock.calls.map((c: unknown[]) => ({
    title: c[1],
    status: c[9],
    recipients: c[10],
    sequence: c[11],
  }));

/** Tippt einen Titel und speichert in einen Konflikt. */
async function saveIntoConflict(save = 'Speichern', outcome = conflict()) {
  mockUpdateEvent.mockResolvedValueOnce(outcome);
  const view = await renderModal();
  typeTitle('Meine Eingabe');
  await clickAndSettle(save);
  return view;
}

beforeEach(() => {
  vi.clearAllMocks();
  mockUpdateEvent.mockReset();
  mockUpdateEvent.mockResolvedValue({ kind: 'saved', sequence: 8, skippedMemberIds: [] });
  mockListEvents.mockReset();
  mockListEvents.mockResolvedValue([FRESH]);
  mockGetEventMembers.mockReset();
  mockGetEventMembers.mockResolvedValue([3]);
});

describe('EventModal: Konflikt beim Speichern (D-14)', () => {
  it('zeigt die Wahl und lässt den Termin-Dialog offen', async () => {
    const { onOpenChange, onSaved } = await saveIntoConflict();

    expect(choice()).toHaveTextContent('Termin wurde geändert');
    expect(choice()).toHaveTextContent(
      'Während du bearbeitet hast, hat sich der Termin geändert, zum Beispiel durch einen Sync. Welcher Stand soll gelten?',
    );
    for (const name of ['Zurück', 'Neuen Stand laden', 'Meinen behalten']) {
      expect(within(choice()!).getByRole('button', { name })).toBeEnabled();
    }
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('„Neuen Stand laden“ zeigt die frische Zeile und gilt als unverändert', async () => {
    const { onOpenChange, onSaved } = await saveIntoConflict();

    await clickAndSettle('Neuen Stand laden');

    expect(choice()).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue('Aus dem Sync');
    expect(screen.getByLabelText('Startzeit')).toHaveValue('18:00');
    expect(screen.getByLabelText('Endzeit')).toHaveValue('20:00');
    expect(screen.getByRole('button', { name: /^Teilnehmer/ })).toHaveTextContent('1 ausgewählt');
    expect(button('Einladung senden')).toBeInTheDocument();
    expect(onSaved).toHaveBeenCalledOnce();
    expect(mockUpdateEvent).toHaveBeenCalledOnce();
    fireEvent.click(button('Abbrechen'));
    expect(choice()).not.toBeInTheDocument();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('nach „Neuen Stand laden“ speichert der Dialog ohne neue Warnung', async () => {
    const { onOpenChange } = await saveIntoConflict();
    await clickAndSettle('Neuen Stand laden');

    typeTitle('Danach geändert');
    await clickAndSettle('Speichern');

    expect(sentCalls()[1]).toEqual({
      title: 'Danach geändert',
      status: 'CONFIRMED',
      recipients: [3],
      sequence: 7,
    });
    expect(choice()).not.toBeInTheDocument();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('veraltete Liste ohne echte Änderung: derselbe Weg führt zum Speichern (G7)', async () => {
    mockListEvents.mockResolvedValue([{ ...EVENT, sequence: 4 }]);
    mockGetEventMembers.mockResolvedValue([1]);
    const { onOpenChange } = await saveIntoConflict('Speichern', conflict(4, 'TENTATIVE'));
    await clickAndSettle('Neuen Stand laden');

    typeTitle('Meine Eingabe');
    await clickAndSettle('Speichern');

    expect(sentCalls()[1]).toMatchObject({ status: 'TENTATIVE', sequence: 4 });
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('„Meinen behalten“ speichert die Eingaben mit Sequenz und Status aus dem Konflikt', async () => {
    const { onOpenChange } = await saveIntoConflict();

    await clickAndSettle('Meinen behalten');

    expect(sentCalls()).toEqual([
      { title: 'Meine Eingabe', status: 'TENTATIVE', recipients: [1], sequence: 3 },
      { title: 'Meine Eingabe', status: 'CONFIRMED', recipients: [1], sequence: 7 },
    ]);
    expect(choice()).not.toBeInTheDocument();
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText(/Sendedialog für/)).not.toBeInTheDocument();
    expect(mockListEvents).not.toHaveBeenCalled();
  });

  it('„Meinen behalten“ nach „Speichern und senden“ öffnet den Sendedialog', async () => {
    mockListEvents.mockResolvedValue([{ ...FRESH, title: 'Meine Eingabe', sequence: 8 }]);
    const { onOpenChange } = await saveIntoConflict('Speichern und senden');
    expect(screen.queryByText(/Sendedialog für/)).not.toBeInTheDocument();

    await clickAndSettle('Meinen behalten');

    expect(screen.getByText('Sendedialog für Meine Eingabe')).toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('wieder ein Konflikt: die Wahl erscheint erneut', async () => {
    const { onOpenChange } = await saveIntoConflict();
    mockUpdateEvent.mockResolvedValueOnce(conflict(9, 'NEGOTIATING'));

    await clickAndSettle('Meinen behalten');
    expect(choice()).toHaveTextContent('Termin wurde geändert');
    expect(onOpenChange).not.toHaveBeenCalled();

    await clickAndSettle('Meinen behalten');
    expect(sentCalls().map((c) => c.sequence)).toEqual([3, 7, 9]);
    expect(sentCalls()[2].status).toBe('NEGOTIATING');
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('inzwischen abgesagt: nur „Neuen Stand laden“ und „Zurück“', async () => {
    mockListEvents.mockResolvedValue([{ ...FRESH, status: 'CANCELLED' }]);
    await saveIntoConflict('Speichern', conflict(7, 'CANCELLED'));

    expect(choice()).toHaveTextContent('Der Termin wurde inzwischen abgesagt.');
    expect(within(choice()!).queryByRole('button', { name: 'Meinen behalten' })).toBeNull();
    expect(within(choice()!).getByRole('button', { name: 'Zurück' })).toBeInTheDocument();

    await clickAndSettle('Neuen Stand laden');

    expect(button('Speichern')).toBeDisabled();
    expect(button('Absage senden')).toBeInTheDocument();
  });

  it('frische Zeile fehlt: Hinweis wie bei „gelöscht“, die Eingaben bleiben', async () => {
    mockListEvents.mockResolvedValue([]);
    const { onSaved, onOpenChange } = await saveIntoConflict();

    await clickAndSettle('Neuen Stand laden');

    expect(choice()).not.toBeInTheDocument();
    expect(screen.getByText(GONE_TEXT)).toBeInTheDocument();
    expect(titleInput()).toHaveValue('Meine Eingabe');
    expect(onSaved).toHaveBeenCalledOnce();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it.each([
    ['list_events', () => mockListEvents.mockRejectedValue('weg')],
    ['get_event_members', () => mockGetEventMembers.mockRejectedValue('weg')],
  ])('%s scheitert: Meldung, die Wahl bleibt offen', async (_name, breakLoad) => {
    breakLoad();
    await saveIntoConflict();

    await clickAndSettle('Neuen Stand laden');

    expect(showApiError).toHaveBeenCalledWith('weg', 'Neuer Stand konnte nicht geladen werden');
    expect(within(choice()!).getByRole('button', { name: 'Neuen Stand laden' })).toBeEnabled();
    await clickAndSettle('Zurück');
    expect(titleInput()).toHaveValue('Meine Eingabe');
  });

  it('solange geladen wird, sind Wahl und Esc gesperrt', async () => {
    mockListEvents.mockReturnValue(new Promise(() => undefined));
    await saveIntoConflict();

    await clickAndSettle('Neuen Stand laden');
    fireEvent.keyDown(document, { key: 'Escape' });
    await tick();

    for (const name of ['Zurück', 'Neuen Stand laden', 'Meinen behalten']) {
      expect(within(choice()!).getByRole('button', { name })).toBeDisabled();
    }
  });

  it.each([
    ['Zurück', () => fireEvent.click(button('Zurück'))],
    ['Esc', () => fireEvent.keyDown(document, { key: 'Escape' })],
  ])('%s: zurück zum Formular, Eingaben und Ausgangsstand bleiben', async (_name, leave) => {
    const { onOpenChange } = await saveIntoConflict();
    mockUpdateEvent.mockResolvedValueOnce(conflict());

    leave();
    await tick();

    expect(choice()).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue('Meine Eingabe');
    expect(onOpenChange).not.toHaveBeenCalled();
    await clickAndSettle('Speichern');
    expect(sentCalls()[1]).toMatchObject({ status: 'TENTATIVE', sequence: 3 });
    expect(choice()).toHaveTextContent('Termin wurde geändert');
  });

  it('nach dem Schließen steht keine alte Wahl mehr offen', async () => {
    const { rerender } = await saveIntoConflict();

    await rerender(false);
    await rerender(true);

    expect(staleChoice()).not.toBeInTheDocument();
  });

  it('nach einem Terminwechsel steht keine alte Wahl mehr offen', async () => {
    const { rerender } = await saveIntoConflict();

    await rerender(true, { ...EVENT, id: 2, uid: 'anderer', title: 'Anderer Termin' });

    expect(staleChoice()).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue('Anderer Termin');
  });
});

// Das Backend nimmt `expected_sequence` als `Option`: Ein falsch benanntes Feld schaltete den
// Vergleich still ab. Darum hier das echte `api.updateEvent` bis zum IPC-Aufruf.
describe('EventModal: Aufruf von update_event', () => {
  it('schickt die Sequenz des geöffneten Termins als `expectedSequence`', async () => {
    const { api } = await vi.importActual<typeof import('@/lib/api')>('@/lib/api');
    mockUpdateEvent.mockImplementation(api.updateEvent);
    const payloads: unknown[] = [];
    mockIPC((cmd, payload) => {
      if (cmd !== 'update_event') return null;
      payloads.push(payload);
      return { kind: 'saved', sequence: 4, skippedMemberIds: [] };
    });
    await renderModal();
    typeTitle('Meine Eingabe');

    await clickAndSettle('Speichern');

    expect(payloads).toEqual([expect.objectContaining({ expectedSequence: EVENT.sequence })]);
  });
});

// D-38: Ein Teilnehmer wurde gelöscht, während der Termin offen war.
describe('EventModal: gelöschter Teilnehmer beim Speichern (D-38)', () => {
  const saved = (skippedMemberIds: number[]) => ({ kind: 'saved', sequence: 8, skippedMemberIds });
  const hint = (description: string) => [
    ['Termin gespeichert', { description, duration: Infinity }],
  ];

  it.each([
    [[2], '1 Teilnehmer gibt es nicht mehr und wurde nicht übernommen.'],
    [[2, 4], '2 Teilnehmer gibt es nicht mehr und wurden nicht übernommen.'],
  ])('„Meinen behalten“, übersprungen %j: schließt und nennt die Zahl', async (ids, text) => {
    const { onOpenChange } = await saveIntoConflict();
    mockUpdateEvent.mockResolvedValueOnce(saved(ids));

    await clickAndSettle('Meinen behalten');

    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(vi.mocked(toast.warning).mock.calls).toEqual(hint(text));
    expect(toast.success).not.toHaveBeenCalled();
  });

  it('ohne Übersprungene bleibt es bei „Termin gespeichert“', async () => {
    await saveIntoConflict();

    await clickAndSettle('Meinen behalten');

    expect(vi.mocked(toast.success).mock.calls).toEqual([['Termin gespeichert']]);
    expect(toast.warning).not.toHaveBeenCalled();
  });

  it('„Meinen behalten“ nach „Speichern und senden“: Hinweis und Sendedialog', async () => {
    mockListEvents.mockResolvedValue([{ ...FRESH, title: 'Meine Eingabe', sequence: 8 }]);
    await saveIntoConflict('Speichern und senden');
    mockUpdateEvent.mockResolvedValueOnce(saved([1]));

    await clickAndSettle('Meinen behalten');

    expect(screen.getByText('Sendedialog für Meine Eingabe')).toBeInTheDocument();
    expect(vi.mocked(toast.warning).mock.calls).toEqual(
      hint('1 Teilnehmer gibt es nicht mehr und wurde nicht übernommen.'),
    );
  });
});

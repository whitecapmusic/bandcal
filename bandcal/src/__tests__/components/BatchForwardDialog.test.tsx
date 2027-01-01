import type { ChangeEvent, ReactNode } from 'react';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { BatchForwardDialog } from '@/components/icloud/BatchForwardDialog';
import type { ICloudEvent } from '@/lib/api';

const mocks = vi.hoisted(() => ({
  listMembers: vi.fn(),
  createEvent: vi.fn(),
  createEventFromIcloud: vi.fn(),
  sendEventInvitation: vi.fn(),
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listMembers: mocks.listMembers,
      createEvent: mocks.createEvent,
      createEventFromIcloud: mocks.createEventFromIcloud,
      sendEventInvitation: mocks.sendEventInvitation,
    },
  };
});

vi.mock('sonner', () => ({ toast: mocks.toast }));
vi.mock('@/hooks/useConflicts', () => ({ useConflicts: () => [] }));
vi.mock('@/components/events/RecipientPicker', () => ({ RecipientPicker: () => null }));

// Radix-Select ist in jsdom nicht stabil bedienbar: native Elemente stattdessen.
vi.mock('@/components/ui/select', () => ({
  Select: ({
    value,
    onValueChange,
    children,
  }: {
    value: string;
    onValueChange: (v: string) => void;
    children: ReactNode;
  }) => (
    <select
      aria-label="Typ"
      value={value}
      onChange={(e: ChangeEvent<HTMLSelectElement>) => onValueChange(e.target.value)}
    >
      <option value="" />
      {children}
    </select>
  ),
  SelectContent: ({ children }: { children: ReactNode }) => <>{children}</>,
  SelectItem: ({ value, children }: { value: string; children: ReactNode }) => (
    <option value={value}>{children}</option>
  ),
  SelectTrigger: () => null,
  SelectValue: () => null,
}));

function icloudEvent(id: number, title: string): ICloudEvent {
  return {
    id,
    uid: `uid-${id}`,
    etag: null,
    href: null,
    title,
    startAt: '2026-04-10T20:00:00.000Z',
    endAt: '2026-04-10T23:00:00.000Z',
    location: 'Club XYZ',
    description: null,
    allDay: 0,
    rawIcs: null,
    lastSyncedAt: '2026-04-01T10:00:00.000Z',
    createdAt: '2026-04-01T10:00:00.000Z',
    forwardedEventId: null,
  };
}

function created(id: number, skippedMemberIds: number[] = []) {
  return { kind: 'created' as const, id, skippedMemberIds };
}

const CHANGED = {
  kind: 'sourceChanged' as const,
  current: {
    title: 'Stadtfest',
    startAt: '2026-04-11T20:00:00.000Z',
    endAt: '2026-04-11T23:00:00.000Z',
    location: 'Club XYZ',
    description: null,
    allDay: 0,
  },
};
const GONE = { kind: 'sourceGone' as const };
const SKIPPED_HINT = '1 Teilnehmer gibt es nicht mehr und wurde nicht übernommen.';

const MAYBE =
  'Bert: Zeitüberschreitung beim Senden nach 60 Sekunden. Die E-Mail ist möglicherweise schon angekommen.';

// Stabile Referenz: der Dialog setzt seinen Zustand bei jedem neuen Array zurueck.
const events = [icloudEvent(11, 'Stadtfest'), icloudEvent(12, 'Clubabend')];

async function forwardAll({ sendImmediately = false } = {}) {
  const onForwarded = vi.fn();
  render(
    <BatchForwardDialog open onOpenChange={vi.fn()} events={events} onForwarded={onForwarded} />,
  );
  await screen.findByText('Alle');
  for (const select of screen.getAllByRole('combobox')) {
    fireEvent.change(select, { target: { value: 'Gig' } });
  }
  if (sendImmediately) {
    fireEvent.click(screen.getByLabelText('E-Mails sofort senden'));
  }
  fireEvent.click(screen.getByRole('button', { name: 'Weiterleiten' }));
  await waitFor(() => {
    expect(onForwarded).toHaveBeenCalled();
  });
  return { onForwarded };
}

describe('BatchForwardDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.listMembers.mockResolvedValue([
      { id: 1, active: 1 },
      { id: 2, active: 1 },
      { id: 3, active: 0 },
    ]);
    mocks.createEvent.mockResolvedValue(7);
    mocks.createEventFromIcloud
      .mockReset()
      .mockResolvedValueOnce(created(101))
      .mockResolvedValueOnce(created(102));
    mocks.sendEventInvitation.mockResolvedValue({
      succeeded: 2,
      failed: 0,
      skipped: 0,
      errors: [],
    });
  });

  it('legt jeden Termin mit genau einem Command an (D-23)', async () => {
    const { onForwarded } = await forwardAll();

    expect(mocks.createEventFromIcloud).toHaveBeenCalledTimes(2);
    expect(mocks.createEventFromIcloud).toHaveBeenNthCalledWith(
      1,
      11,
      'Stadtfest',
      '2026-04-10T20:00:00.000Z',
      '2026-04-10T23:00:00.000Z',
      'Club XYZ',
      null,
      null,
      false,
      'Gig',
      [1, 2],
      {
        title: 'Stadtfest',
        startAt: '2026-04-10T20:00:00.000Z',
        endAt: '2026-04-10T23:00:00.000Z',
        location: 'Club XYZ',
        description: null,
        allDay: 0,
      },
    );
    expect(mocks.createEvent).not.toHaveBeenCalled();
    expect(mocks.toast.success).toHaveBeenCalledWith('2 Termine weitergeleitet', {
      duration: 4000,
    });
    expect(onForwarded).toHaveBeenCalledTimes(1);
  });

  it('laeuft nach einer Ablehnung weiter und zeigt die Meldung des Backends', async () => {
    // AppError kommt ueber die IPC-Bruecke als reiner String an.
    mocks.createEventFromIcloud
      .mockReset()
      .mockRejectedValueOnce('Dieser iCloud-Termin wurde bereits in BandCal übernommen')
      .mockResolvedValueOnce(created(102));

    await forwardAll();

    expect(mocks.createEventFromIcloud).toHaveBeenCalledTimes(2);
    expect(mocks.createEventFromIcloud.mock.calls[1]?.[0]).toBe(12);
    expect(mocks.createEvent).not.toHaveBeenCalled();
    expect(mocks.toast.warning).toHaveBeenCalledWith(
      '1 von 2 Termine weitergeleitet — "Stadtfest": Dieser iCloud-Termin wurde bereits in BandCal übernommen',
      { duration: Infinity },
    );
  });

  it('zaehlt einen Termin auch bei gescheitertem Versand als weitergeleitet', async () => {
    mocks.sendEventInvitation.mockRejectedValueOnce('SMTP error: Verbindung abgelehnt');

    await forwardAll({ sendImmediately: true });

    expect(mocks.sendEventInvitation.mock.calls).toEqual([[101], [102]]);
    expect(mocks.toast.warning).toHaveBeenCalledWith(
      '2 von 2 Termine weitergeleitet — Versand für "Stadtfest" fehlgeschlagen: SMTP error: Verbindung abgelehnt',
      { duration: Infinity },
    );
  });

  it('nennt denselben Fehlertext nur einmal, mit allen betroffenen Terminen', async () => {
    mocks.sendEventInvitation.mockRejectedValue('Der Mailserver ist nicht bestätigt.');

    await forwardAll({ sendImmediately: true });

    expect(mocks.toast.warning).toHaveBeenCalledWith(
      '2 von 2 Termine weitergeleitet — Versand für "Stadtfest", "Clubabend" fehlgeschlagen: Der Mailserver ist nicht bestätigt.',
      { duration: Infinity },
    );
  });

  // SEC-13 / D-23: failed > 0 im Ergebnis ist kein Erfolg. Termine und Mails
  // werden getrennt gezählt.
  it('warnt mit Grund, wenn Mails im Ergebnis gescheitert sind', async () => {
    mocks.sendEventInvitation.mockResolvedValueOnce({
      succeeded: 0,
      failed: 2,
      skipped: 0,
      errors: [MAYBE, 'Cora: abgelehnt'],
    });

    await forwardAll({ sendImmediately: true });

    expect(mocks.toast.success).not.toHaveBeenCalled();
    expect(mocks.toast.warning).toHaveBeenCalledWith(
      `2 von 2 Termine weitergeleitet, 2 E-Mails fehlgeschlagen — Versand für "Stadtfest": ${MAYBE} (und 1 weiterer Fehler)`,
      { duration: Infinity },
    );
  });

  // D-23: Der Hinweis darf nicht hinter dem Fehler eines früheren Termins verschwinden.
  it('nennt den Grund je Termin, auch wenn ein früherer Termin sicher scheiterte', async () => {
    mocks.sendEventInvitation
      .mockResolvedValueOnce({ succeeded: 0, failed: 1, skipped: 0, errors: ['Anna: abgelehnt'] })
      .mockResolvedValueOnce({ succeeded: 0, failed: 1, skipped: 0, errors: [MAYBE] });

    await forwardAll({ sendImmediately: true });

    expect(mocks.toast.warning).toHaveBeenCalledWith(
      `2 von 2 Termine weitergeleitet, 2 E-Mails fehlgeschlagen — Versand für "Stadtfest": Anna: abgelehnt; Versand für "Clubabend": ${MAYBE}`,
      { duration: Infinity },
    );
  });
  // D-28: geänderte oder verschwundene Quellen werden weder angelegt noch verschickt.
  it('verschickt einen in iCloud geänderten Termin nicht und nennt ihn beim Namen', async () => {
    mocks.createEventFromIcloud
      .mockReset()
      .mockResolvedValueOnce(CHANGED)
      .mockResolvedValueOnce(created(102));

    await forwardAll({ sendImmediately: true });

    expect(mocks.sendEventInvitation.mock.calls).toEqual([[102]]);
    expect(mocks.toast.success).not.toHaveBeenCalled();
    expect(mocks.toast.warning).toHaveBeenCalledWith(
      '1 von 2 Termine weitergeleitet — In iCloud geändert und deshalb nicht weitergeleitet: "Stadtfest"',
      { duration: Infinity },
    );
  });

  it('nennt einen in iCloud verschwundenen Termin', async () => {
    mocks.createEventFromIcloud
      .mockReset()
      .mockResolvedValueOnce(GONE)
      .mockResolvedValueOnce(created(102));

    await forwardAll({ sendImmediately: true });

    expect(mocks.sendEventInvitation.mock.calls).toEqual([[102]]);
    expect(mocks.toast.warning).toHaveBeenCalledWith(
      '1 von 2 Termine weitergeleitet — In iCloud nicht mehr vorhanden: "Stadtfest"',
      { duration: Infinity },
    );
  });

  // Die Termine des Dialogs sind ein Momentstand: er muss auch ohne Erfolg schließen,
  // `onForwarded` lädt die Importliste neu.
  it('meldet alle geänderten Termine als Fehler und lädt die Liste trotzdem neu', async () => {
    mocks.createEventFromIcloud.mockReset().mockResolvedValue(CHANGED);

    const { onForwarded } = await forwardAll({ sendImmediately: true });

    expect(mocks.sendEventInvitation).not.toHaveBeenCalled();
    expect(mocks.toast.error).toHaveBeenCalledWith(
      'Weiterleitung fehlgeschlagen: In iCloud geändert und deshalb nicht weitergeleitet: "Stadtfest", "Clubabend"',
      { duration: Infinity },
    );
    expect(onForwarded).toHaveBeenCalledTimes(1);
  });

  it('zählt auch einen geänderten Termin im Fortschritt mit', async () => {
    let finish!: (value: unknown) => void;
    mocks.createEventFromIcloud
      .mockReset()
      .mockResolvedValueOnce(CHANGED)
      .mockReturnValueOnce(new Promise((resolve) => (finish = resolve)));
    const onForwarded = vi.fn();
    render(
      <BatchForwardDialog open onOpenChange={vi.fn()} events={events} onForwarded={onForwarded} />,
    );
    await screen.findByText('Alle');
    for (const select of screen.getAllByRole('combobox')) {
      fireEvent.change(select, { target: { value: 'Gig' } });
    }

    fireEvent.click(screen.getByRole('button', { name: 'Weiterleiten' }));

    expect(await screen.findByText('1 von 2 Termine weitergeleitet...')).toBeInTheDocument();
    finish(created(102));
    await waitFor(() => {
      expect(onForwarded).toHaveBeenCalled();
    });
  });

  // D-38: dieselbe id in zwei Terminen ist ein Teilnehmer.
  it('warnt einmal vor übersprungenen Teilnehmern statt Erfolg zu melden', async () => {
    mocks.createEventFromIcloud
      .mockReset()
      .mockResolvedValueOnce(created(101, [2]))
      .mockResolvedValueOnce(created(102, [2]));

    await forwardAll();

    expect(mocks.toast.success).not.toHaveBeenCalled();
    expect(mocks.toast.warning.mock.calls).toEqual([
      [`2 von 2 Termine weitergeleitet — ${SKIPPED_HINT}`, { duration: Infinity }],
    ]);
  });
});

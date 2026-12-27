import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { toast } from 'sonner';
import Events from '@/routes/Events';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus, SendResult } from '@/lib/api';

// EVT-06 / D-05 / D-09: die Naht Events-Route -> StatusBadge -> useEventsPage ->
// CancelDialog -> api. Beide Enden einzeln zu testen reicht nicht: der Status darf
// erst durch den Dialog-Button gesetzt werden, nicht schon durch die Badge-Auswahl.

const mockListEvents = vi.fn();
const mockUpdateEventStatus = vi.fn();
const mockSendEventCancel = vi.fn();
const mockListen = vi.fn();
const mockMembersBatch = vi.fn();
const catchUpHolder = vi.hoisted(() => ({ on: false }));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: unknown[]) => mockListen(...args) as Promise<() => void>,
}));

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false }),
}));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));

// SMTP gesetzt, Sync-Nachholweg aus (caldav_connected 0): V1b, ohne Provider-Aufwand.
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: {
      ...mockSettings,
      smtp_host: 'smtp.testband.de',
      ...(catchUpHolder.on
        ? { auto_send_mail_on_sync: 1, caldav_connected: 1, enabled_event_types: 'gig' }
        : {}),
    },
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
      listEvents: (...args: unknown[]) => mockListEvents(...args) as Promise<unknown>,
      getEventMembersBatch: (...args: unknown[]) => mockMembersBatch(...args) as Promise<unknown>,
      listBlockers: () => Promise.resolve([]),
      listMembers: () => Promise.resolve([mockMember]),
      getConflictsForEvents: () => Promise.resolve([]),
      getSendStatusesBatch: () => Promise.resolve({ '1': SENT_STATUS }),
      updateEventStatus: (...args: unknown[]) => mockUpdateEventStatus(...args) as Promise<unknown>,
      sendEventCancel: (...args: unknown[]) => mockSendEventCancel(...args) as Promise<unknown>,
    },
  };
});

const SENT_STATUS: EventSendStatus = {
  last_sent_at: '2099-01-01T10:00:00.000Z',
  has_pending_update: false,
  has_sent_request: true,
  has_current_recipient: false,
  has_pending_member: false,
  method: 'REQUEST',
  recipients: [
    {
      member_id: 1,
      member_name: 'Max Mustermann',
      status: 'sent',
      sent_at: '2099-01-01T10:00:00.000Z',
      error: null,
    },
  ],
};

// Weit in der Zukunft, damit die Liste (Standard: ohne Vergangene) den Termin zeigt.
const CONFIRMED: BandEvent = {
  ...mockEvent,
  id: 1,
  title: 'Sommerfest',
  event_type: 'Gig',
  status: 'CONFIRMED',
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};

async function renderEventsAndChooseAbgesagt() {
  const user = userEvent.setup();
  render(
    <MemoryRouter>
      <Events />
    </MemoryRouter>,
  );
  await screen.findByText('Sommerfest');
  // Das Status-Badge zeigt „Bestätigt“; die Filterchips oben tragen dieselben Labels,
  // das Badge ist deshalb der Button innerhalb der Terminzeile mit Chevron.
  const badge = screen
    .getAllByRole('button', { name: 'Bestätigt' })
    .find((b) => b.querySelector('svg'));
  expect(badge).toBeDefined();
  await user.click(badge!);
  await user.click(await screen.findByRole('menuitem', { name: 'Abgesagt' }));
  return user;
}

beforeEach(() => {
  vi.clearAllMocks();
  mockListEvents.mockResolvedValue([CONFIRMED]);
  mockListen.mockImplementation(() => Promise.resolve(vi.fn()));
  mockMembersBatch.mockResolvedValue({ '1': [1] });
  catchUpHolder.on = false;
  mockUpdateEventStatus.mockResolvedValue(undefined);
});

describe('Events cancel flow (EVT-06 seam)', () => {
  it('badge "Abgesagt" opens the one dialog without changing the status; failed send keeps it open and says "nicht abgesagt"', async () => {
    mockSendEventCancel.mockRejectedValue('SMTP-Host ist nicht erreichbar');
    const user = await renderEventsAndChooseAbgesagt();

    expect(await screen.findByText('Termin absagen?')).toBeInTheDocument();
    // der alte Badge-eigene Bestätigungsdialog existiert nicht mehr
    expect(screen.queryByText('Termin wirklich absagen?')).not.toBeInTheDocument();
    // Status ist vor der Bestätigung unverändert
    expect(mockUpdateEventStatus).not.toHaveBeenCalled();
    expect(mockSendEventCancel).not.toHaveBeenCalled();

    const listCallsBefore = mockListEvents.mock.calls.length;
    await user.click(screen.getByRole('button', { name: 'Absagen und E-Mail senden' }));

    await waitFor(() =>
      expect(toast.error).toHaveBeenCalledWith(
        'Absage fehlgeschlagen: SMTP-Host ist nicht erreichbar',
        { description: 'Der Termin wurde nicht abgesagt.', duration: Infinity },
      ),
    );
    expect(mockSendEventCancel).toHaveBeenCalledWith(1, undefined);
    // frischer Statuslesezugriff vor der Aussage (Pitfall 10)
    expect(mockListEvents.mock.calls.length).toBeGreaterThan(listCallsBefore);
    // Dialog bleibt offen (Pitfall 4: preventDefault am Action-Button)
    expect(screen.getByText('Termin absagen?')).toBeInTheDocument();
    expect(mockUpdateEventStatus).not.toHaveBeenCalled();
  });

  it('successful send closes the dialog and reloads the list', async () => {
    const result: SendResult = { succeeded: 2, failed: 0, skipped: 0, errors: [] };
    mockSendEventCancel.mockResolvedValue(result);
    const user = await renderEventsAndChooseAbgesagt();
    await screen.findByText('Termin absagen?');

    const listCallsBefore = mockListEvents.mock.calls.length;
    await user.click(screen.getByRole('button', { name: 'Absagen und E-Mail senden' }));

    await waitFor(() => expect(screen.queryByText('Termin absagen?')).not.toBeInTheDocument());
    expect(toast.success).toHaveBeenCalledWith('2/2 Absagen gesendet', { duration: 4000 });
    await waitFor(() => expect(mockListEvents.mock.calls.length).toBeGreaterThan(listCallsBefore));
    // der Status wird allein über sendEventCancel gesetzt
    expect(mockUpdateEventStatus).not.toHaveBeenCalled();
  });

  // [WR-02] Ein fehlgeschlagener Mitglieder-Batch ist „unbekannt“, nicht „keine
  // Mitglieder“: Der Dialog darf den Sync-Weg weder zusagen noch verneinen.
  it('member batch failed -> the dialog neither promises nor denies the sync path', async () => {
    catchUpHolder.on = true;
    mockMembersBatch.mockRejectedValue(new Error('offline'));
    await renderEventsAndChooseAbgesagt();
    await screen.findByText('Termin absagen?');
    expect(screen.getByText(/lässt sich gerade nicht feststellen/)).toBeInTheDocument();
    expect(screen.queryByText(/auch nicht beim Sync/)).not.toBeInTheDocument();
  });

  it('member batch ok (known members) -> the known V1a promise', async () => {
    catchUpHolder.on = true;
    await renderEventsAndChooseAbgesagt();
    await screen.findByText('Termin absagen?');
    expect(screen.getByText(/geht erst beim nächsten „Synchronisieren/)).toBeInTheDocument();
    expect(screen.queryByText(/lässt sich gerade nicht feststellen/)).not.toBeInTheDocument();
  });
});

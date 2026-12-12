import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, fireEvent } from '@testing-library/react';
import { EventModal } from '@/components/events/EventModal';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus } from '@/lib/api';

// WR-02 (Phase 05 review), die Naht EventModal -> useEventForm -> CancelDialog:
// Der Modal-Weg reichte `originalRecipientIds` ([] solange nicht geladen oder bei
// Ladefehler) als „Mitglieder bekannt“ durch. Ein Ladefehler wurde so zur
// Verneinung „Beim Sync wird sie nicht verschickt“. Jetzt zählt nur
// `recipientsLoaded`; sonst „unbekannt“ -> neutraler Text.

const mockGetEventMembers = vi.fn();
const mockGetEventSendStatus = vi.fn();

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: {
      ...mockSettings,
      smtp_host: 'smtp.testband.de',
      auto_send_mail_on_sync: 1,
      caldav_connected: 1,
      enabled_event_types: 'gig, Probe',
    },
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/components/events/SendDialog', () => ({ SendDialog: () => null }));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(vi.fn()) }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getEventMembers: (...args: unknown[]) => mockGetEventMembers(...args) as Promise<unknown>,
      getEventSendStatus: (...args: unknown[]) =>
        mockGetEventSendStatus(...args) as Promise<unknown>,
      listMembers: () => Promise.resolve([mockMember]),
    },
  };
});

const CANCELLED: BandEvent = {
  ...mockEvent,
  id: 7,
  event_type: 'Probe',
  status: 'CANCELLED',
};

const CANCEL_OWED: EventSendStatus = {
  last_sent_at: '2026-01-01T10:00:00.000Z',
  has_pending_update: true,
  has_sent_request: true,
  has_current_recipient: false,
  has_pending_member: false,
  method: 'REQUEST',
  recipients: [],
};

async function openCancelDialog() {
  render(
    <EventModal
      open
      onOpenChange={vi.fn()}
      event={CANCELLED}
      eventMemberIds={undefined}
      onSaved={vi.fn()}
    />,
  );
  const trigger = await screen.findByRole('button', { name: 'Absage senden' });
  // Sendestatus und Mitglieder sind asynchron: erst nach dem Laden klicken.
  await waitFor(() => expect(mockGetEventSendStatus).toHaveBeenCalled());
  await waitFor(() => expect(mockGetEventMembers).toHaveBeenCalled());
  await new Promise((r) => setTimeout(r, 0));
  fireEvent.click(trigger);
  await screen.findByRole('alertdialog');
}

beforeEach(() => {
  vi.clearAllMocks();
  mockGetEventSendStatus.mockResolvedValue(CANCEL_OWED);
});

describe('EventModal -> CancelDialog: member load state reaches the dialog', () => {
  it('members failed to load -> neutral text, no "Beim Sync wird sie nicht verschickt"', async () => {
    mockGetEventMembers.mockRejectedValue(new Error('offline'));
    await openCancelDialog();
    expect(screen.getByText(/lässt sich gerade nicht feststellen/)).toBeInTheDocument();
    expect(screen.queryByText(/Beim Sync wird sie nicht verschickt/)).not.toBeInTheDocument();
  });

  it('members loaded -> known variant (sync promise), not the neutral text', async () => {
    mockGetEventMembers.mockResolvedValue([1]);
    await openCancelDialog();
    expect(
      screen.getByText(/geht erst beim nächsten „Synchronisieren & E-Mails senden“/),
    ).toBeInTheDocument();
    expect(screen.queryByText(/lässt sich gerade nicht feststellen/)).not.toBeInTheDocument();
  });
});

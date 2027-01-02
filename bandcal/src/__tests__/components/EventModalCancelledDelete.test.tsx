import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { EventModal } from '@/components/events/EventModal';
import { SettingsProvider } from '@/hooks/useSettings';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus } from '@/lib/api';
import { resetPendingDeletesForTests } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';

// D-21/D-22, die Naht EventModal -> useEventForm -> api: Ein abgesagter Termin, der niemanden
// erreicht hat, lässt sich löschen und läuft dabei nie in den Absage-Weg. Ersetzt ist nur
// `@/lib/api`; Fenster, Hook, Einstellungen und Rückfrage sind echt.

const mockGetEventSendStatus = vi.fn();
const mockDeleteEvent = vi.fn();
const mockCancelAndDeleteEvent = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => Promise.resolve(mockSettings),
      listMembers: () => Promise.resolve([mockMember]),
      getEventMembers: () => Promise.resolve([1]),
      checkConflicts: () => Promise.resolve([]),
      getEventSendStatus: (...args: unknown[]) =>
        mockGetEventSendStatus(...args) as Promise<unknown>,
      deleteEvent: (...args: unknown[]) => mockDeleteEvent(...args) as Promise<unknown>,
      cancelAndDeleteEvent: (...args: unknown[]) =>
        mockCancelAndDeleteEvent(...args) as Promise<unknown>,
    },
  };
});

const CANCELLED: BandEvent = { ...mockEvent, id: 7, status: 'CANCELLED' };

/** Nur gescheiterte Einladungen: `last_sent_at` ist gesetzt, erreicht wurde niemand. */
const ONLY_FAILED: EventSendStatus = {
  last_sent_at: '2026-01-01T10:00:00.000Z',
  has_pending_update: false,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
  method: 'REQUEST',
  recipients: [
    {
      member_id: 1,
      member_name: 'Anna',
      status: 'failed',
      sent_at: '2026-01-01T10:00:00.000Z',
      error: '550 abgelehnt',
    },
  ],
};

const NACHWEIS = 'Abgesagte Termine bleiben als Nachweis erhalten und können nicht gelöscht werden';
const UNKNOWN = 'Der Versandstand ist nicht bekannt. Schließe den Termin und öffne ihn erneut.';

async function renderModal() {
  const onOpenChange = vi.fn();
  render(
    <SettingsProvider>
      <EventModal
        open
        onOpenChange={onOpenChange}
        event={CANCELLED}
        eventMemberIds={[1]}
        onSaved={vi.fn()}
      />
    </SettingsProvider>,
  );
  const button = await screen.findByRole('button', { name: 'Termin löschen' });
  await waitFor(() => expect(mockGetEventSendStatus).toHaveBeenCalledWith(7));
  return { button, onOpenChange };
}

beforeEach(() => {
  vi.clearAllMocks();
  resetPendingDeletesForTests();
  resetSyncActivityForTests();
  mockDeleteEvent.mockResolvedValue(undefined);
});

describe('EventModal: abgesagten Termin löschen', () => {
  it('nur gescheiterte Einladungen -> Knopf frei, „Löschen“ ruft deleteEvent', async () => {
    mockGetEventSendStatus.mockResolvedValue(ONLY_FAILED);
    const user = userEvent.setup();
    const { button, onOpenChange } = await renderModal();

    await waitFor(() => expect(button).toBeEnabled());
    expect(button).not.toHaveAttribute('title');
    expect(screen.getByRole('button', { name: 'Speichern' })).toBeDisabled();

    await user.click(button);
    const confirm = await screen.findByRole('alertdialog', { name: 'Termin löschen?' });
    const confirmDelete = within(confirm).getByRole('button', { name: 'Löschen' });
    await waitFor(() => expect(confirmDelete).toBeEnabled());
    await user.click(confirmDelete);

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(mockDeleteEvent).toHaveBeenCalledWith(7);
    expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
  });

  it('erreicht -> gesperrt mit dem Nachweis-Text', async () => {
    mockGetEventSendStatus.mockResolvedValue({ ...ONLY_FAILED, has_sent_request: true });
    const { button } = await renderModal();

    await waitFor(() => expect(button).toHaveAttribute('title', NACHWEIS));
    expect(button).toBeDisabled();
  });

  it('Statusabfrage gescheitert -> gesperrt, Versandstand unbekannt', async () => {
    mockGetEventSendStatus.mockRejectedValue('Datenbank gesperrt');
    const { button } = await renderModal();

    await waitFor(() => expect(button).toHaveAttribute('title', UNKNOWN));
    expect(button).toBeDisabled();
  });

  it('Rückfrage abbrechen -> Fokus wieder auf „Termin löschen“', async () => {
    // Nur die erste Abfrage antwortet: Eine neue beim Öffnen ließe den Stand offen.
    mockGetEventSendStatus
      .mockResolvedValueOnce(ONLY_FAILED)
      .mockReturnValue(new Promise(() => undefined));
    const user = userEvent.setup();
    const { button } = await renderModal();
    await waitFor(() => expect(button).toBeEnabled());

    await user.click(button);
    const confirm = await screen.findByRole('alertdialog', { name: 'Termin löschen?' });
    await user.click(within(confirm).getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    await waitFor(() => expect(button).toHaveFocus());
    expect(button).toBeEnabled();
    expect(mockDeleteEvent).not.toHaveBeenCalled();
  });
});

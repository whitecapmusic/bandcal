import { describe, it, expect, vi } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { EventModal } from '@/components/events/EventModal';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import { settleFrames } from '@/test/settleFrames';

// Läuft „Absagen und löschen“, darf kein Speichern oder Senden den Dialog schließen: Das Ende
// des Löschens träfe sonst den inzwischen geöffneten Termin.

let fail: (reason: string) => void;

vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ settings: mockSettings, loading: false }),
}));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listMembers: () => Promise.resolve([mockMember]),
      checkConflicts: () => Promise.resolve([]),
      getEventSendStatus: () => Promise.resolve({ has_sent_request: true, recipients: [] }),
      cancelAndDeleteEvent: () =>
        new Promise((_, reject) => {
          fail = reject;
        }),
    },
  };
});

describe('EventModal während des Löschens', () => {
  it('sperrt Speichern und Senden, danach bleibt der Fokus im Dialog', async () => {
    globalThis.ResizeObserver ??= class {
      observe() {}
      unobserve() {}
      disconnect() {}
    };
    const user = userEvent.setup();
    render(
      <EventModal
        open
        onOpenChange={() => undefined}
        event={{ ...mockEvent, status: 'TENTATIVE' }}
        eventMemberIds={[1]}
        onSaved={() => undefined}
      />,
    );
    await settleFrames();
    const remove = screen.getByRole('button', { name: 'Termin löschen' });
    await user.click(remove);
    const confirmDelete = screen.getByRole('button', { name: 'Absagen und löschen' });
    await waitFor(() => expect(confirmDelete).toBeEnabled());
    await user.click(confirmDelete);
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());

    const save = screen.getByRole('button', { name: 'Speichern' });
    const send = screen.getByRole('button', { name: 'Update senden' });
    expect(save).toBeDisabled();
    expect(send).toBeDisabled();

    await act(async () => {
      fail('Mailserver nicht erreichbar');
      await settleFrames();
    });
    expect(save).toBeEnabled();
    expect(send).toBeEnabled();
    expect(remove).toHaveFocus();
  });
});

import { useState } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { EventModal } from '@/components/events/EventModal';
import { MemberModal } from '@/components/members/MemberModal';
import { useKeepFocusWhileBusy } from '@/hooks/useKeepFocusWhileBusy';
import { mockBlocker, mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import { settleFrames } from '@/test/settleFrames';

// Scheitert das Speichern, bleibt der Dialog offen. In WebView2 lag der Fokus danach auf
// `body`, weil der Speicherknopf währenddessen gesperrt ist (live gemessen).

const save = vi.fn();

vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('@/hooks/useSyncState', () => ({ useSyncState: () => ({ isSyncing: false }) }));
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
      getEventMembers: () => Promise.resolve([1]),
      getEventSendStatus: () => Promise.resolve(null),
      checkConflicts: () => Promise.resolve([]),
      updateEvent: () => save() as Promise<unknown>,
      updateBlocker: () => save() as Promise<unknown>,
      updateMember: () => save() as Promise<unknown>,
    },
  };
});

let fail: (reason: string) => void;

beforeEach(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  save.mockReset().mockImplementation(
    () =>
      new Promise((_, reject) => {
        fail = reject;
      }),
  );
});

const noop = () => undefined;
const dialogs = {
  Termin: (
    <EventModal
      open
      onOpenChange={noop}
      event={{ ...mockEvent, status: 'TENTATIVE' }}
      prefill={null}
      onSaved={noop}
    />
  ),
  Sperrtermin: (
    <BlockerModal
      open
      onOpenChange={noop}
      editBlocker={mockBlocker}
      initialDate={null}
      members={[mockMember]}
      onSaved={noop}
    />
  ),
  Mitglied: <MemberModal open onOpenChange={noop} member={mockMember} feeds={[]} onSaved={noop} />,
};

/** jsdom lässt einem gesperrten Knopf den Fokus, WebView2 nicht. */
async function browserDropsFocus(button: HTMLElement) {
  await waitFor(() => expect(button).toBeDisabled());
  act(() => {
    // jsdom ignoriert `blur()` auf gesperrten Knöpfen.
    button.removeAttribute('disabled');
    button.blur();
    button.setAttribute('disabled', '');
  });
  expect(document.body).toHaveFocus();
}

describe('Fokus nach gescheitertem Speichern', () => {
  it.each(Object.entries(dialogs))('%s: kehrt auf „Speichern“ zurück', async (_, dialog) => {
    const user = userEvent.setup();
    render(dialog);
    await settleFrames();
    const button = screen.getByRole('button', { name: 'Speichern' });
    await user.click(button);
    await browserDropsFocus(button);

    await act(async () => {
      fail('Datenbank gesperrt');
      await settleFrames();
    });
    expect(button).toBeEnabled();
    expect(button).toHaveFocus();
  });
});

describe('Fokus nach „Meinen behalten“', () => {
  // Öffner der Rückfrage ist der Speicherknopf, beim Schließen ist er wieder gesperrt.
  it.each(['Speichern', 'Speichern und senden'])(
    '„%s“, erneut gescheitert: liegt auf dem Titelfeld',
    async (name) => {
      save.mockResolvedValueOnce({ kind: 'conflict', sequence: 7, status: 'TENTATIVE' });
      const user = userEvent.setup();
      render(dialogs.Termin);
      await settleFrames();
      if (name !== 'Speichern') await user.type(screen.getByLabelText(/^Titel/), ' neu');
      await user.click(screen.getByRole('button', { name }));
      await user.click(await screen.findByRole('button', { name: 'Meinen behalten' }));
      await act(() => settleFrames());

      await act(async () => {
        fail('Datenbank gesperrt');
        await settleFrames();
      });
      expect(screen.getByLabelText(/^Titel/)).toHaveFocus();
    },
  );
});

describe('useKeepFocusWhileBusy', () => {
  function Harness({ active }: { active?: boolean }) {
    const [busy, setBusy] = useState(false);
    useKeepFocusWhileBusy(busy, active);
    return (
      <>
        <button type="button" disabled={busy} onClick={() => setBusy(true)}>
          Speichern
        </button>
        <button type="button" onClick={() => setBusy(false)}>
          Woanders
        </button>
      </>
    );
  }

  it('nimmt niemandem den Fokus weg', async () => {
    const user = userEvent.setup();
    render(<Harness />);
    await user.click(screen.getByRole('button', { name: 'Speichern' }));
    await user.click(screen.getByRole('button', { name: 'Woanders' }));
    expect(screen.getByRole('button', { name: 'Speichern' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Woanders' })).toHaveFocus();
  });

  it('greift nicht, wenn der Dialog schon schließt', async () => {
    const user = userEvent.setup();
    render(<Harness active={false} />);
    const button = screen.getByRole('button', { name: 'Speichern' });
    await user.click(button);
    await browserDropsFocus(button);
    act(() => screen.getByRole('button', { name: 'Woanders' }).click());
    expect(button).toBeEnabled();
    expect(document.body).toHaveFocus();
  });
});

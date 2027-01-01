import { useState } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemberModal } from '@/components/members/MemberModal';
import { mockMember } from '@/__tests__/fixtures/fixtures';
import { settleFrames } from '@/test/settleFrames';

// Während des Speicherns schließt der Dialog nicht: Der Ausgang ist noch offen, und eine
// Rückfrage „Änderungen verwerfen?“ käme zu spät.

const save = vi.fn();

vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('@/hooks/useSyncState', () => ({ useSyncState: () => ({ isSyncing: false }) }));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: { ...original.api, updateMember: () => save() as Promise<unknown> },
  };
});

let succeed: () => void;

beforeEach(() => {
  save.mockReset().mockImplementation(
    () =>
      new Promise<void>((resolve) => {
        succeed = resolve;
      }),
  );
});

const onClose = vi.fn();

function Harness() {
  const [open, setOpen] = useState(true);
  return (
    <MemberModal
      open={open}
      onOpenChange={(next) => {
        onClose(next);
        setOpen(next);
      }}
      member={mockMember}
      feeds={[]}
      onSaved={() => undefined}
    />
  );
}

const question = () => screen.queryByText('Änderungen verwerfen?');

describe('MemberModal während des Speicherns', () => {
  beforeEach(() => onClose.mockReset());

  it.each(['Esc', 'Schließen', 'Abbrechen'])('%s schließt nicht und fragt nicht', async (way) => {
    const user = userEvent.setup();
    render(<Harness />);
    await settleFrames();
    await user.type(screen.getByLabelText(/^Name/), 'x');
    await user.click(screen.getByRole('button', { name: 'Speichern' }));

    if (way === 'Esc') await user.keyboard('{Escape}');
    else await user.click(screen.getByRole('button', { name: way }));

    expect(question()).not.toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();

    await act(async () => {
      succeed();
      await settleFrames();
    });
    expect(onClose).toHaveBeenCalledExactlyOnceWith(false);
    expect(question()).not.toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });
});

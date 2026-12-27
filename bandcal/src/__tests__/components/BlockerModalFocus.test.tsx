import { useState } from 'react';
import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { mockMember } from '@/__tests__/fixtures/fixtures';
import type { CreateBlockerResult } from '@/lib/api';

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));

const mockCreateBlocker = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      createBlocker: (...args: unknown[]) => mockCreateBlocker(...args) as Promise<unknown>,
    },
  };
});

// Stabile Referenzen: der Formular-Hook setzt bei neuem `initialDate` alles zurück.
const initialDate = new Date(2026, 2, 20);
const members = [mockMember];

interface HostProps {
  showOpener?: boolean;
  returnFocusFallback?: () => HTMLElement | null;
}

function Host({ showOpener = true, returnFocusFallback }: HostProps) {
  const [open, setOpen] = useState(false);

  return (
    <>
      {showOpener && (
        <button type="button" onClick={() => setOpen(true)}>
          Öffner
        </button>
      )}
      <button type="button" id="ersatz">
        Ersatz
      </button>
      <BlockerModal
        open={open}
        onOpenChange={setOpen}
        editBlocker={null}
        initialDate={initialDate}
        members={members}
        prefilledMemberId={mockMember.id}
        onSaved={vi.fn()}
        returnFocusFallback={returnFocusFallback}
      />
    </>
  );
}

const fallback = () => document.getElementById('ersatz');

async function openModal(props: HostProps = {}) {
  const user = userEvent.setup();
  const view = render(<Host {...props} />);
  const opener = screen.getByRole('button', { name: 'Öffner' });
  await user.click(opener);
  const dialog = await screen.findByRole('dialog', { name: 'Neuer Blocker' });
  await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
  return { user, view, opener, dialog };
}

const dialogGone = () => expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

beforeAll(() => {
  // Radix positioniert die Datumsauswahl mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

describe('BlockerModal — Fokus-Rückgabe (D-22)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    const result: CreateBlockerResult = { totalInserted: 1, truncated: false };
    mockCreateBlocker.mockResolvedValue(result);
  });

  it('Esc gibt den Fokus an den Öffner zurück', async () => {
    const { user, opener } = await openModal();

    await user.keyboard('{Escape}');

    await waitFor(() => expect(opener).toHaveFocus());
    dialogGone();
  });

  it('„Abbrechen“ gibt den Fokus an den Öffner zurück', async () => {
    const { user, opener } = await openModal();

    await user.click(screen.getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(opener).toHaveFocus());
    dialogGone();
  });

  it('nach erfolgreichem Speichern liegt der Fokus wieder auf dem Öffner', async () => {
    const { user, opener } = await openModal();

    await user.type(screen.getByLabelText(/^Titel/), 'Probe');
    await user.click(screen.getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(opener).toHaveFocus());
    expect(mockCreateBlocker).toHaveBeenCalledTimes(1);
    dialogGone();
  });

  it('ist der Öffner beim Schließen ausgehängt, geht der Fokus an returnFocusFallback', async () => {
    const { user, view, opener } = await openModal({ returnFocusFallback: fallback });

    view.rerender(<Host showOpener={false} returnFocusFallback={fallback} />);
    expect(opener).not.toBeInTheDocument();
    await user.keyboard('{Escape}');

    await waitFor(() => expect(fallback()).toHaveFocus());
    dialogGone();
  });

  it('Esc in der Datumsauswahl lässt den Dialog offen und behält den Öffner', async () => {
    const { user, opener, dialog } = await openModal();
    const dateButton = screen.getByRole('button', { name: 'Startdatum' });

    await user.click(dateButton);
    const grid = await screen.findByRole('grid', { name: 'Datum wählen' });
    await waitFor(() => expect(dateButton).not.toHaveFocus());
    await user.keyboard('{Escape}');

    await waitFor(() => expect(dateButton).toHaveFocus());
    expect(grid).not.toBeInTheDocument();
    expect(dialog).toBeInTheDocument();

    // Das verschachtelte Popover hat den gemerkten Öffner nicht überschrieben.
    await user.keyboard('{Escape}');
    await waitFor(() => expect(opener).toHaveFocus());
  });
});

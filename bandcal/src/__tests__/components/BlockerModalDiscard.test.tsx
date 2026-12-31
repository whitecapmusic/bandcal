import { useState } from 'react';
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, fireEvent, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { mockBlocker, mockMember } from '@/__tests__/fixtures/fixtures';
import type { Blocker } from '@/lib/api';

// D-11/G9: Eingaben gehen nur mit Zustimmung verloren, weder durch einen Schließweg noch durch
// einen Klick auf eine Meldung.

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

const mockCreateBlocker = vi.fn();
const mockUpdateBlocker = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      createBlocker: (...args: unknown[]) => mockCreateBlocker(...args) as Promise<unknown>,
      updateBlocker: (...args: unknown[]) => mockUpdateBlocker(...args) as Promise<unknown>,
    },
  };
});

const PROMPT = 'Änderungen verwerfen?';

/** Radix hängt seinen „Klick daneben“-Listener erst in einem `setTimeout(0)` an. */
const tick = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

// Stabile Referenzen: der Formular-Hook setzt bei neuem `initialDate` alles zurück.
const initialDate = new Date(2026, 2, 20);
const members = [mockMember];

let toaster: HTMLElement;

const toastButton = () => {
  const button = toaster.querySelector('button');
  if (!button) throw new Error('Meldung fehlt');
  return button;
};

function overlay(): Element {
  const element = document.querySelector('.bg-black\\/50');
  if (!element) throw new Error('Overlay fehlt');
  return element;
}

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  vi.clearAllMocks();
  mockCreateBlocker.mockResolvedValue({ totalInserted: 1, truncated: false });
  mockUpdateBlocker.mockResolvedValue(undefined);
  toaster = document.createElement('ol');
  toaster.setAttribute('data-sonner-toaster', 'true');
  toaster.innerHTML = '<li><button type="button">Rückgängig</button></li>';
  document.body.appendChild(toaster);
});

afterEach(() => {
  toaster.remove();
});

const titleInput = () => screen.getByLabelText(/^Titel/);

function typeTitle(value: string) {
  fireEvent.change(titleInput(), { target: { value } });
}

async function renderModal(editBlocker: Blocker | null = null) {
  const onOpenChange = vi.fn();
  const onSaved = vi.fn();
  const modal = (open: boolean) => (
    <BlockerModal
      open={open}
      onOpenChange={onOpenChange}
      editBlocker={editBlocker}
      initialDate={initialDate}
      members={members}
      prefilledMemberId={mockMember.id}
      onSaved={onSaved}
    />
  );
  const view = render(modal(true));
  await tick();
  return { onOpenChange, setOpen: (open: boolean) => view.rerender(modal(open)) };
}

const closeWays: [string, () => void][] = [
  ['Esc', () => fireEvent.keyDown(titleInput(), { key: 'Escape' })],
  ['X', () => fireEvent.click(screen.getByRole('button', { name: 'Schließen' }))],
  ['Klick auf das Overlay', () => fireEvent.pointerDown(overlay())],
  ['„Abbrechen“', () => fireEvent.click(screen.getByRole('button', { name: 'Abbrechen' }))],
];

describe('BlockerModal: Rückfrage vor dem Verwerfen (D-11)', () => {
  describe.each([
    ['neu', null],
    ['bearbeiten', mockBlocker],
  ])('%s', (_mode, blocker) => {
    it.each(closeWays)('%s: geändert fragt nach', async (_name, close) => {
      const { onOpenChange } = await renderModal(blocker);
      typeTitle('Geändert');

      close();

      expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
      expect(onOpenChange).not.toHaveBeenCalled();
    });

    it.each(closeWays)('%s: unverändert schließt', async (_name, close) => {
      const { onOpenChange } = await renderModal(blocker);

      close();

      expect(onOpenChange).toHaveBeenCalledWith(false);
      expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    });
  });

  it('Speichern schließt ohne Rückfrage', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(mockCreateBlocker).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('während des Speicherns schließt nichts', async () => {
    mockCreateBlocker.mockReturnValue(new Promise(() => undefined));
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');
    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));
    await waitFor(() => expect(mockCreateBlocker).toHaveBeenCalled());

    fireEvent.keyDown(titleInput(), { key: 'Escape' });
    await tick();

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('schließt der Elternteil den Dialog, bleibt keine Rückfrage stehen', async () => {
    const { setOpen } = await renderModal();
    typeTitle('Geändert');
    fireEvent.keyDown(titleInput(), { key: 'Escape' });
    await screen.findByRole('alertdialog');

    setOpen(false);
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    setOpen(true);
    await tick();

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });
});

function Host() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Öffner
      </button>
      <BlockerModal
        open={open}
        onOpenChange={setOpen}
        editBlocker={null}
        initialDate={initialDate}
        members={members}
        prefilledMemberId={mockMember.id}
        onSaved={vi.fn()}
      />
    </>
  );
}

describe('BlockerModal: Fokus rund um die Rückfrage', () => {
  async function openDirty() {
    const user = userEvent.setup();
    render(<Host />);
    const opener = screen.getByRole('button', { name: 'Öffner' });
    await user.click(opener);
    await screen.findByRole('dialog', { name: 'Neuer Blocker' });
    await user.type(titleInput(), 'Probe');
    await user.keyboard('{Escape}');
    const prompt = await screen.findByRole('alertdialog');
    return { user, opener, prompt };
  }

  it('„Abbrechen“ in der Rückfrage behält Eingabe und Fokus', async () => {
    const { user, prompt } = await openDirty();

    await user.click(within(prompt).getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    await waitFor(() => expect(titleInput()).toHaveFocus());
    expect(titleInput()).toHaveValue('Probe');
  });

  it('„Verwerfen“ schließt und gibt den Fokus an den Öffner zurück', async () => {
    const { user, opener, prompt } = await openDirty();

    await user.click(within(prompt).getByRole('button', { name: 'Verwerfen' }));

    await waitFor(() => expect(opener).toHaveFocus());
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(document.body.style.pointerEvents).not.toBe('none');
  });
});

describe('BlockerModal: Meldungen über dem Dialog (G9)', () => {
  it.each([
    ['unverändert', null],
    ['geändert', 'Geändert'],
  ])('Zeiger auf eine Meldung lässt den Dialog offen (%s)', async (_name, title) => {
    const { onOpenChange } = await renderModal();
    if (title) typeTitle(title);

    fireEvent.pointerDown(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue(title ?? '');
  });

  it('Fokus auf einer Meldung lässt den Dialog offen', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    act(() => toastButton().focus());
    fireEvent.focusIn(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });
});

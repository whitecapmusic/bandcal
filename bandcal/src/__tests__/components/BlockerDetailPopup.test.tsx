import { useState, type ComponentProps } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, within, waitFor, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { BlockerDetailPopup } from '@/components/blockers/BlockerDetailPopup';
import { mockBlocker } from '@/__tests__/fixtures/fixtures';
import type { Blocker, BlockerSeriesScope } from '@/lib/api';

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));

const mockGetBlockerSeriesScope = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getBlockerSeriesScope: (...args: unknown[]) =>
        mockGetBlockerSeriesScope(...args) as Promise<unknown>,
    },
  };
});

const seriesBlocker: Blocker = {
  ...mockBlocker,
  id: 7,
  member_id: 1,
  title: 'Probe',
  source: 'manual',
  deletable: 1,
  recurrence_group_id: 'rg-1',
};

async function openSeriesDialog(scope: BlockerSeriesScope) {
  mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
  const anchor = document.createElement('div');
  document.body.appendChild(anchor);
  render(
    <BlockerDetailPopup
      blocker={seriesBlocker}
      memberName="Test"
      memberColor="#3B82F6"
      anchorEl={anchor}
      onClose={vi.fn()}
      onEdit={vi.fn()}
      onDelete={vi.fn()}
    />,
  );
  fireEvent.click(screen.getByRole('button', { name: 'Löschen' }));
  return screen.findByRole('alertdialog');
}

describe('BlockerDetailPopup — Serien-Lösch-Dialog (D-02)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('stapelt die Buttons wie der Listen-Dialog (gleiche Breite, gleiche Reihenfolge)', async () => {
    const dialog = await openSeriesDialog({ thisMemberCount: 3, totalCount: 6, memberCount: 2 });

    expect(dialog.className).toContain('w-[420px]');
    const buttons = within(dialog).getAllByRole('button');
    expect(buttons.map((b) => b.textContent)).toEqual([
      'Nur diesen',
      'Alle Wiederholungen (nur dieses Mitglied)',
      'Für alle Mitglieder löschen',
      'Abbrechen',
    ]);
    for (const b of buttons) expect(b.className).toContain('w-full');
    for (const b of buttons.slice(0, 3)) expect(b.className).not.toContain('font-medium');
    expect(buttons[0].parentElement!.className).toContain('flex flex-col gap-2');
  });

  it('letzte Instanz: genau eine Option bleibt in der horizontalen Reihe', async () => {
    const dialog = await openSeriesDialog({ thisMemberCount: 1, totalCount: 1, memberCount: 1 });

    const buttons = within(dialog).getAllByRole('button');
    expect(buttons.map((b) => b.textContent)).toEqual(['Abbrechen', 'Nur diesen']);
    expect(buttons[0].parentElement!.className).toContain('justify-end');
    for (const b of buttons) expect(b.className).not.toContain('w-full');
    // UI-SPEC: Dialog-Buttons einheitlich 400, auch die einzelne Option
    expect(buttons[1].className).not.toContain('font-medium');
  });
});

const feedBlocker: Blocker = {
  ...mockBlocker,
  id: 8,
  title: 'Aus dem Feed',
  note: null,
  source: 'feed',
  deletable: 0,
};

type HostProps = Partial<
  Pick<
    ComponentProps<typeof BlockerDetailPopup>,
    'openedByKeyboard' | 'returnFocusTo' | 'siblingPosition' | 'onShowNext'
  >
> & { next?: Blocker };

/** Kleine Seite: hält Öffner, Anker und den gezeigten Blocker. */
function Host({ next, onShowNext, ...popupProps }: HostProps) {
  const [blocker, setBlocker] = useState<Blocker | null>(null);
  const [anchor, setAnchor] = useState<HTMLElement | null>(null);

  return (
    <>
      <button
        type="button"
        ref={setAnchor}
        onClick={() => setBlocker({ ...seriesBlocker, note: 'Notiz' })}
      >
        Öffner
      </button>
      {/* Eigenes Rückgabe-Ziel: nur `returnFocusTo` kann den Fokus hierher bringen. */}
      <button type="button" id="zelle">
        Zelle
      </button>
      <button type="button">Woanders</button>
      <BlockerDetailPopup
        {...popupProps}
        blocker={blocker}
        memberName="Test"
        memberColor="#3B82F6"
        anchorEl={anchor}
        onClose={() => setBlocker(null)}
        onEdit={vi.fn()}
        onDelete={vi.fn()}
        onShowNext={() => {
          onShowNext?.();
          if (next) setBlocker(next);
        }}
      />
    </>
  );
}

const cell = () => document.getElementById('zelle');

async function openPopup(props: HostProps = {}) {
  const user = userEvent.setup();
  render(<Host {...props} />);
  const opener = screen.getByRole('button', { name: 'Öffner' });
  await user.click(opener);
  const popup = await screen.findByRole('dialog');
  return { user, opener, popup };
}

/** Radix gibt den Fokus in `setTimeout(0)` zurück. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

const closeButton = () => screen.getByRole('button', { name: 'Schließen' });

describe('BlockerDetailPopup — Tastatur, Fokus und Blättern (D-14, D-22)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('per Tastatur geöffnet liegt der Fokus auf „Schließen“, nicht auf einer Lösch-Aktion', async () => {
    await openPopup({ openedByKeyboard: true });

    await waitFor(() => expect(closeButton()).toHaveFocus());
  });

  it('ohne openedByKeyboard bleibt der Fokus beim Öffner', async () => {
    const { opener } = await openPopup();
    await settle();

    expect(opener).toHaveFocus();
  });

  it('Esc gibt den Fokus an das Ziel aus returnFocusTo', async () => {
    const { user } = await openPopup({ openedByKeyboard: true, returnFocusTo: cell });
    await waitFor(() => expect(closeButton()).toHaveFocus());

    await user.keyboard('{Escape}');

    await waitFor(() => expect(cell()).toHaveFocus());
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('„Schließen“ gibt den Fokus an das Ziel aus returnFocusTo', async () => {
    const { user } = await openPopup({ openedByKeyboard: true, returnFocusTo: cell });
    await waitFor(() => expect(closeButton()).toHaveFocus());

    await user.keyboard('{Enter}');

    await waitFor(() => expect(cell()).toHaveFocus());
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('nimmt den Fokus nicht weg, wenn er beim Schließen schon woanders liegt', async () => {
    const returnFocusTo = vi.fn(cell);
    const { user } = await openPopup({ openedByKeyboard: true, returnFocusTo });
    const elsewhere = screen.getByRole('button', { name: 'Woanders' });

    await user.click(elsewhere);
    await settle();

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(elsewhere).toHaveFocus();
    expect(returnFocusTo).not.toHaveBeenCalled();
  });

  it('Serie, Abbrechen: Anfangsfokus auf „Abbrechen“, danach Ziel aus returnFocusTo', async () => {
    mockGetBlockerSeriesScope.mockResolvedValueOnce({
      thisMemberCount: 3,
      totalCount: 6,
      memberCount: 2,
    });
    const { user } = await openPopup({ openedByKeyboard: true, returnFocusTo: cell });

    await user.click(screen.getByRole('button', { name: 'Löschen' }));
    const dialog = await screen.findByRole('alertdialog');
    const cancel = within(dialog).getByRole('button', { name: 'Abbrechen' });
    await waitFor(() => expect(cancel).toHaveFocus());
    await settle();

    await user.keyboard('{Enter}');

    await waitFor(() => expect(cell()).toHaveFocus());
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('returnFocusTo liefert null: kein Fehler', async () => {
    const onError = vi.fn();
    window.addEventListener('error', onError);
    const returnFocusTo = vi.fn(() => null);
    const { user } = await openPopup({ openedByKeyboard: true, returnFocusTo });
    await waitFor(() => expect(closeButton()).toHaveFocus());

    await user.keyboard('{Escape}');
    await waitFor(() => expect(returnFocusTo).toHaveBeenCalled());

    expect(onError).not.toHaveBeenCalled();
    expect(document.body).toHaveFocus();
    window.removeEventListener('error', onError);
  });

  it('zeigt „Sperre 1 von 2“ und behält beim Blättern den Fokus auf „Nächste Sperre“', async () => {
    const onShowNext = vi.fn();
    const { user, popup } = await openPopup({
      siblingPosition: { index: 1, total: 2 },
      onShowNext,
      next: feedBlocker,
    });
    expect(within(popup).getByRole('status')).toHaveTextContent('Sperre 1 von 2');
    const next = within(popup).getByRole('button', { name: 'Nächste Sperre' });

    await user.click(next);

    expect(onShowNext).toHaveBeenCalledTimes(1);
    // Feed-Blocker: Notiz, Bearbeiten und Löschen sind weg, der Knopf bleibt derselbe.
    expect(within(popup).getByText('Importiert aus Feed')).toBeInTheDocument();
    expect(within(popup).queryByRole('button', { name: 'Löschen' })).not.toBeInTheDocument();
    expect(within(popup).getByRole('button', { name: 'Nächste Sperre' })).toBe(next);
    expect(next).toHaveFocus();
  });

  it.each([
    ['ohne siblingPosition', undefined],
    ['bei total 1', { index: 1, total: 1 }],
  ])('%s: weder Zähler noch „Nächste Sperre“', async (_name, siblingPosition) => {
    const { popup } = await openPopup({ siblingPosition });

    expect(within(popup).queryByRole('status')).not.toBeInTheDocument();
    expect(within(popup).queryByRole('button', { name: 'Nächste Sperre' })).not.toBeInTheDocument();
  });

  it('der Dialog heißt „Sperre: Probe“', async () => {
    await openPopup();

    expect(screen.getByRole('dialog', { name: 'Sperre: Probe' })).toBeInTheDocument();
  });

  it('rote Knöpfe im Löschdialog haben dunkle Schrift, „Schließen“ bleibt beim Hover lesbar', async () => {
    const dialog = await openSeriesDialog({ thisMemberCount: 3, totalCount: 6, memberCount: 2 });

    for (const b of within(dialog).getAllByRole('button').slice(0, 3)) {
      expect(b.className).toContain('text-destructive-foreground');
      expect(b.className).not.toContain('text-white');
    }
    // Außerhalb des modalen Dialogs ist alles aria-hidden.
    const close = screen.getByRole('button', { name: 'Schließen', hidden: true });
    expect(close.className).toContain('hover:text-accent-foreground');
    expect(close.className).not.toContain('hover:text-foreground');
  });

  it('verwirft den Serien-Dialog, wenn während der Abfrage eine andere Sperre gezeigt wird', async () => {
    let answer: (scope: BlockerSeriesScope) => void = () => {};
    mockGetBlockerSeriesScope.mockReturnValueOnce(
      new Promise<BlockerSeriesScope>((resolve) => {
        answer = resolve;
      }),
    );
    const { user } = await openPopup({
      siblingPosition: { index: 1, total: 2 },
      next: feedBlocker,
    });

    await user.click(screen.getByRole('button', { name: 'Löschen' }));
    await user.click(screen.getByRole('button', { name: 'Nächste Sperre' }));
    await act(async () => {
      answer({ thisMemberCount: 3, totalCount: 6, memberCount: 2 });
      await Promise.resolve();
    });
    await settle();

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });
});

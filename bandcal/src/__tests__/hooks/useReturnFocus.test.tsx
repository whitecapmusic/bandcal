import { useRef, useState } from 'react';
import { describe, it, expect, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Dialog } from 'radix-ui';
import { useReturnFocus } from '@/hooks/useReturnFocus';

// D-22: Ein Radix-Dialog ohne Trigger gibt den Fokus sonst an body ab.

interface HarnessProps {
  /** Liefert die Ersatzstelle null. */
  withoutFallback?: boolean;
  modal?: boolean;
  /** Läuft, nachdem der Hook über den Fokus beim Schließen entschieden hat. */
  onClosed: () => void;
}

function Harness({ withoutFallback, modal, onClosed }: HarnessProps) {
  const [open, setOpen] = useState(false);
  const [openerShown, setOpenerShown] = useState(true);
  const fallbackRef = useRef<HTMLButtonElement>(null);
  const returnFocus = useReturnFocus(() => (withoutFallback ? null : fallbackRef.current));

  return (
    <>
      {openerShown && (
        <button type="button" onClick={() => setOpen(true)}>
          Öffner
        </button>
      )}
      <button type="button" ref={fallbackRef}>
        Ersatz
      </button>
      <button type="button">Woanders</button>
      <Dialog.Root open={open} onOpenChange={setOpen} modal={modal}>
        <Dialog.Portal>
          <Dialog.Content
            aria-describedby={undefined}
            onOpenAutoFocus={returnFocus.onOpenAutoFocus}
            onCloseAutoFocus={(e) => {
              returnFocus.onCloseAutoFocus(e);
              onClosed();
            }}
          >
            <Dialog.Title>Dialog</Dialog.Title>
            <button type="button" onClick={() => setOpenerShown(false)}>
              Öffner entfernen
            </button>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </>
  );
}

function setup(props: Omit<HarnessProps, 'onClosed'> = {}) {
  const user = userEvent.setup();
  const onClosed = vi.fn();
  render(<Harness {...props} onClosed={onClosed} />);
  const button = (name: string) => screen.getByRole('button', { name });
  /** Esc und warten, bis Radix (setTimeout 0) den Fokus vergeben hat. */
  async function close(times = 1) {
    await user.keyboard('{Escape}');
    await waitFor(() => expect(onClosed).toHaveBeenCalledTimes(times));
  }
  return { user, button, close, onClosed };
}

describe('useReturnFocus', () => {
  it('gibt den Fokus nach Esc an den Öffner zurück', async () => {
    const { user, button, close } = setup();
    await user.click(button('Öffner'));
    expect(screen.getByRole('dialog')).toContainElement(document.activeElement as HTMLElement);

    await close();

    expect(button('Öffner')).toHaveFocus();
  });

  it('nimmt den Ersatz, wenn der Öffner beim Schließen ausgehängt ist', async () => {
    const { user, button, close } = setup();
    await user.click(button('Öffner'));
    await user.click(button('Öffner entfernen'));

    await close();

    expect(button('Ersatz')).toHaveFocus();
  });

  it('lässt den Fokus ohne Fehler liegen, wenn auch der Ersatz null ist', async () => {
    const { user, button, close } = setup({ withoutFallback: true });
    await user.click(button('Öffner'));
    await user.click(button('Öffner entfernen'));

    await close();

    expect(document.body).toHaveFocus();
  });

  it('vergisst den Öffner vom vorigen Mal, wenn ohne Fokus geöffnet wird', async () => {
    const { user, button, close } = setup();
    await user.click(button('Öffner'));
    await close(1);
    button('Öffner').blur();
    expect(document.body).toHaveFocus();

    // fireEvent.click fokussiert den Knopf nicht.
    fireEvent.click(button('Öffner'));
    await screen.findByRole('dialog');
    await close(2);

    expect(button('Ersatz')).toHaveFocus();
  });

  it('nimmt den Fokus nicht weg, wenn er schon woanders liegt', async () => {
    // Nur ohne Fokusfalle kann der Fokus den offenen Dialog verlassen.
    const { user, button, onClosed } = setup({ modal: false });
    await user.click(button('Öffner'));

    await user.click(button('Woanders'));
    await waitFor(() => expect(onClosed).toHaveBeenCalled());

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(button('Woanders')).toHaveFocus();
  });
});

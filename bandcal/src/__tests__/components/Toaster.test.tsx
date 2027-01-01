import { afterEach, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Dialog } from 'radix-ui';
import { toast } from 'sonner';
import { Toaster } from '@/components/ui/sonner';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import { keepOpenForToast } from '@/lib/toastOutside';
import { ErrorToast } from '@/components/ui/ErrorToast';
import { settleFrames } from '@/test/settleFrames';

vi.mock('@/hooks/useSettings', () => ({ useSettings: () => ({ settings: mockSettings }) }));

afterEach(() => {
  act(() => void toast.dismiss());
});

// Screenreader lesen den Namen des Bereichs bei Alt+T vor, sonner nennt ihn sonst „Notifications“.
it('nennt den Meldungsbereich auf Deutsch', () => {
  render(<Toaster />);
  expect(screen.getByRole('region', { name: /^Meldungen/ })).toBeInTheDocument();
});

it('Alt+T erreicht „Rückgängig“ über einem modalen Dialog, Eingabe und Fokus bleiben', async () => {
  const user = userEvent.setup();
  const undo = vi.fn();
  const onOpenChange = vi.fn();
  render(
    <>
      <Dialog.Root open onOpenChange={onOpenChange}>
        <Dialog.Portal>
          <Dialog.Content aria-describedby={undefined} onInteractOutside={keepOpenForToast}>
            <Dialog.Title>Termin bearbeiten</Dialog.Title>
            <input aria-label="Titel" defaultValue="" />
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
      <Toaster />
    </>,
  );
  const input = screen.getByLabelText<HTMLInputElement>('Titel');
  await user.type(input, 'Getippt');
  act(() => void toast('Termin gelöscht', { action: { label: 'Rückgängig', onClick: undo } }));
  // Steht noch eine zweite Meldung, gibt sonner den Fokus nicht selbst zurück.
  act(() => void toast('Sync abgeschlossen'));
  const button = await screen.findByText('Rückgängig');

  fireEvent.keyDown(document.activeElement!, { key: 't', code: 'KeyT', altKey: true });
  await settleFrames();
  expect(document.activeElement).toBe(button.closest('ol'));
  // Nichts markiert: Das nächste Zeichen ersetzt die Eingabe nicht.
  expect([input.selectionStart, input.selectionEnd]).toEqual([7, 7]);

  act(() => button.focus());
  expect(button).toHaveFocus();
  await user.keyboard('{Enter}');
  expect(undo).toHaveBeenCalledOnce();
  await waitFor(() => expect(input).toHaveFocus());
  expect(input).toHaveValue('Getippt');
  expect(onOpenChange).not.toHaveBeenCalled();
});

function ModalWithToaster({ field = true }: { field?: boolean }) {
  return (
    <>
      <Dialog.Root open>
        <Dialog.Portal>
          <Dialog.Content aria-describedby={undefined} onInteractOutside={keepOpenForToast}>
            <Dialog.Title>Termin bearbeiten</Dialog.Title>
            {field && <input aria-label="Titel" defaultValue="" />}
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
      <Toaster />
    </>
  );
}

it('ein Mausklick auf den Meldungstext gibt den Fokus in den Dialog zurück', async () => {
  // jsdom kennt kein Pointer-Capture, sonner ruft es beim Drücken auf.
  Object.assign(Element.prototype, { setPointerCapture: () => undefined });
  const user = userEvent.setup();
  render(<ModalWithToaster />);
  const input = screen.getByLabelText<HTMLInputElement>('Titel');
  await user.type(input, 'Getippt');
  // Wie die „Rückgängig“-Meldungen: über dem Dialog anklickbar.
  act(() => void toast('Termin gelöscht', { style: { pointerEvents: 'auto' } }));

  await user.click(await screen.findByText('Termin gelöscht'));

  expect(input).toHaveFocus();
});

it('lässt markierten Meldungstext markiert', async () => {
  render(<ModalWithToaster />);
  act(() => screen.getByLabelText('Titel').focus());
  act(() => void toast('Termin gelöscht'));
  const text = await screen.findByText('Termin gelöscht');
  const item = text.closest('li')!;

  // Ziehen über den Text: Fokus auf der Meldung, Auswahl steht, dann `click`.
  act(() => item.focus());
  window.getSelection()!.selectAllChildren(text);
  fireEvent.click(text);

  expect(item).toHaveFocus();
  expect(window.getSelection()!.toString()).toBe('Termin gelöscht');
  window.getSelection()!.removeAllRanges();
});

it('springt nicht zu einem inzwischen ausgehängten Ursprung zurück', async () => {
  const view = render(<ModalWithToaster />);
  const input = screen.getByLabelText('Titel');
  act(() => input.focus());
  act(
    () =>
      void toast('Termin gelöscht', {
        action: { label: 'Rückgängig', onClick: (e) => e.preventDefault() },
      }),
  );
  const button = await screen.findByText('Rückgängig');
  act(() => button.focus());
  view.rerender(<ModalWithToaster field={false} />);
  const focus = vi.spyOn(input, 'focus');

  fireEvent.click(button);

  expect(focus).not.toHaveBeenCalled();
});

it('„Rückgängig“ gibt den Fokus auch zurück, wenn anderswo Text markiert ist', async () => {
  render(<ModalWithToaster />);
  const input = screen.getByLabelText('Titel');
  act(() => input.focus());
  act(
    () =>
      void toast('Termin gelöscht', {
        action: { label: 'Rückgängig', onClick: (e) => e.preventDefault() },
      }),
  );
  const button = await screen.findByText('Rückgängig');
  act(() => button.focus());
  window.getSelection()!.selectAllChildren(screen.getByText('Termin bearbeiten'));

  fireEvent.click(button);

  expect(input).toHaveFocus();
  window.getSelection()!.removeAllRanges();
});

it('„Details anzeigen“ per Tastatur lässt den Fokus auf dem Knopf', async () => {
  const user = userEvent.setup();
  render(<ModalWithToaster />);
  const input = screen.getByLabelText('Titel');
  act(() => input.focus());
  act(
    () =>
      void toast.custom((id) => (
        <ErrorToast id={id} message="Speichern fehlgeschlagen" details="SQLITE_BUSY" />
      )),
  );
  const details = await screen.findByRole('button', { name: 'Details anzeigen' });
  act(() => details.focus());

  await user.keyboard('{Enter}');

  expect(screen.getByText('SQLITE_BUSY')).toBeInTheDocument();
  expect(details).toHaveFocus();
  expect(details).toHaveAttribute('aria-expanded', 'true');

  // Mit der Maus geht es danach im Formular weiter.
  fireEvent.click(details, { detail: 1 });
  expect(input).toHaveFocus();
});

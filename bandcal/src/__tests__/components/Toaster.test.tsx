import { afterEach, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Dialog } from 'radix-ui';
import { toast } from 'sonner';
import { Toaster } from '@/components/ui/sonner';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import { keepOpenForToast } from '@/lib/toastOutside';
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

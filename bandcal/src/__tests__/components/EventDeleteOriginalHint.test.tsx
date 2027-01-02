import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen } from '@testing-library/react';
import { mockIPC } from '@tauri-apps/api/mocks';
import { EventModalDialogs } from '@/components/events/EventModalDialogs';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent } from '@/__tests__/fixtures/fixtures';

// D-23, D-44: Die Rückfrage sagt vorher, ob das Original in iCloud gelöscht wird oder bleibt.

vi.mock('@/components/events/SendDialog', () => ({ SendDialog: () => null }));
vi.mock('@/components/events/CancelDialog', () => ({ CancelDialog: () => null }));

const UNDOABLE = 'Der Termin wird gelöscht. Du kannst das 10 Sekunden lang rückgängig machen.';
const FINAL =
  'Der Termin wird dauerhaft gelöscht. Diese Aktion kann nicht rückgängig gemacht werden.';
const CANCEL =
  'Allen Teilnehmern wird eine Absage-E-Mail (ICS METHOD:CANCEL) gesendet, die iCloud-Kopie wird entfernt und der Termin wird als „Abgesagt" markiert. Diese Aktion kann nicht rückgängig gemacht werden.';
/** Absage-Text, wenn das Original bleibt: ohne entfernte iCloud-Kopie. */
const CANCEL_KEPT =
  'Allen Teilnehmern wird eine Absage-E-Mail (ICS METHOD:CANCEL) gesendet und der Termin wird als „Abgesagt" markiert. Diese Aktion kann nicht rückgängig gemacht werden.';
const DELETED = ' Auch das Original in iCloud wird gelöscht.';
const KEPT = ' Das Original in iCloud bleibt bestehen, bei einer Serie mit allen Terminen.';
const MAYBE =
  ' Stammt der Termin aus iCloud, wird auch das Original dort gelöscht. Eine Serie bleibt bestehen.';

interface Query {
  id: number;
  answer: (fate: unknown) => void;
  fail: (reason: string) => void;
}

let queries: Query[];

beforeEach(() => {
  queries = [];
  mockIPC((cmd, args) => {
    if (cmd !== 'event_delete_removes_icloud_original') return null;
    return new Promise((resolve, reject) => {
      queries.push({ id: (args as { id: number }).id, answer: resolve, fail: reject });
    });
  });
});

afterEach(() => vi.restoreAllMocks());

interface Props {
  open?: boolean;
  eventId?: number | null;
  hasBeenSent?: boolean;
}

function dialogs({ open = true, eventId = 1, hasBeenSent = false }: Props) {
  return (
    <EventModalDialogs
      isEdit={eventId !== null}
      event={eventId === null ? null : { ...mockEvent, id: eventId }}
      deleteConfirmOpen={open}
      onDeleteConfirmOpenChange={vi.fn()}
      onDelete={vi.fn()}
      hasBeenSent={hasBeenSent}
      sendDialogOpen={false}
      onSendDialogOpenChange={vi.fn()}
      onSent={vi.fn()}
      cancelDialogOpen={false}
      onCancelDialogOpenChange={vi.fn()}
      onCancelled={vi.fn()}
    />
  );
}

const confirmDialog = () => screen.getByRole('alertdialog');
const deleteButton = (name = 'Löschen') => screen.getByRole('button', { name });
const cancelButton = () => screen.getByRole('button', { name: 'Abbrechen' });

/** Lässt die offene Abfrage `index` antworten. */
async function answer(fate: unknown, index = 0) {
  await act(async () => {
    queries[index].answer(fate);
    await Promise.resolve();
  });
}

const VARIANTS = [
  {
    name: 'nie eingeladen',
    idle: true,
    sent: false,
    text: UNDOABLE,
    keptText: UNDOABLE,
    button: 'Löschen',
  },
  {
    name: 'während ein Sync läuft',
    idle: false,
    sent: false,
    text: FINAL,
    keptText: FINAL,
    button: 'Löschen',
  },
  {
    name: 'eingeladen',
    idle: true,
    sent: true,
    text: CANCEL,
    keptText: CANCEL_KEPT,
    button: 'Absagen und löschen',
  },
];

describe('Löschrückfrage: Original in iCloud', () => {
  describe.each(VARIANTS)('$name', ({ idle, sent, text, keptText, button }) => {
    beforeEach(() => resetSyncActivityForTests({ idle }));

    it('Antwort „deleted“: der Satz steht hinter dem bisherigen Text', async () => {
      render(dialogs({ hasBeenSent: sent }));
      expect(queries.map((q) => q.id)).toEqual([1]);

      await answer('deleted');

      expect(confirmDialog()).toHaveAccessibleDescription(text + DELETED);
      expect(deleteButton(button)).toBeEnabled();
    });

    it('Antwort „kept“: das Original bleibt, Löschen frei', async () => {
      render(dialogs({ hasBeenSent: sent }));

      await answer('kept');

      expect(confirmDialog()).toHaveAccessibleDescription(keptText + KEPT);
      expect(deleteButton(button)).toBeEnabled();
    });

    it.each(['none', null, 'vielleicht', true])(
      'Antwort %s: Text wie bisher ohne Zusatz',
      async (fate) => {
        render(dialogs({ hasBeenSent: sent }));

        await answer(fate);

        expect(confirmDialog()).toHaveAccessibleDescription(text);
        expect(deleteButton(button)).toBeEnabled();
      },
    );

    it('Antwort steht aus: Löschen gesperrt, „Abbrechen“ bedienbar', () => {
      render(dialogs({ hasBeenSent: sent }));

      expect(deleteButton(button)).toBeDisabled();
      expect(cancelButton()).toBeEnabled();
      expect(cancelButton()).toHaveFocus();
      expect(confirmDialog()).toHaveAccessibleDescription(text);
    });

    it('Abfrage scheitert: vorsichtiger Satz, Löschen frei, kein Absturz', async () => {
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
      render(dialogs({ hasBeenSent: sent }));

      await act(async () => {
        queries[0].fail('Datenbank gesperrt');
        await Promise.resolve();
      });

      expect(confirmDialog()).toHaveAccessibleDescription(text + MAYBE);
      expect(deleteButton(button)).toBeEnabled();
      expect(warn).toHaveBeenCalledWith(expect.any(String), 'Datenbank gesperrt');
    });
  });

  describe('Öffnen und Schließen', () => {
    beforeEach(() => resetSyncActivityForTests({ idle: true }));

    it('die späte Antwort zu Termin 1 zählt nicht für Termin 2', async () => {
      const { rerender } = render(dialogs({ eventId: 1 }));
      rerender(dialogs({ eventId: 1, open: false }));
      rerender(dialogs({ eventId: 2 }));
      expect(queries.map((q) => q.id)).toEqual([1, 2]);

      await answer('deleted', 0);

      expect(deleteButton()).toBeDisabled();
      expect(confirmDialog()).toHaveAccessibleDescription(UNDOABLE);

      await answer('none', 1);

      expect(deleteButton()).toBeEnabled();
      expect(confirmDialog()).toHaveAccessibleDescription(UNDOABLE);
    });

    it('wechselt der Termin bei offener Rückfrage, gilt die alte Antwort nicht mehr', async () => {
      const { rerender } = render(dialogs({ eventId: 1 }));
      await answer('kept');
      rerender(dialogs({ eventId: 2 }));

      expect(queries.map((q) => q.id)).toEqual([1, 2]);
      expect(deleteButton()).toBeDisabled();
      expect(confirmDialog()).toHaveAccessibleDescription(UNDOABLE);
    });

    it('jedes Öffnen fragt neu und sperrt bis zur neuen Antwort', async () => {
      const { rerender } = render(dialogs({}));
      await answer('deleted');
      rerender(dialogs({ open: false }));
      rerender(dialogs({}));

      expect(queries.map((q) => q.id)).toEqual([1, 1]);
      expect(deleteButton()).toBeDisabled();
      expect(confirmDialog()).toHaveAccessibleDescription(UNDOABLE);
    });

    it('geschlossene Rückfrage fragt nicht', () => {
      render(dialogs({ open: false }));

      expect(queries).toEqual([]);
    });

    it('ohne gespeicherten Termin: keine Abfrage, keine Sperre', () => {
      render(dialogs({ eventId: null }));

      expect(queries).toEqual([]);
      expect(deleteButton()).toBeEnabled();
      expect(confirmDialog()).toHaveAccessibleDescription(UNDOABLE);
    });
  });
});

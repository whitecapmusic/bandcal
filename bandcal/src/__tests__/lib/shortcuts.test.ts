import { createElement as h } from 'react';
import { describe, it, expect } from 'vitest';
import { render } from '@testing-library/react';
import { AlertDialog, Dialog, DropdownMenu, Popover } from 'radix-ui';
import { isAnyDialogOpen, OPEN_DIALOG_SELECTOR } from '@/lib/shortcuts';
import { MemberDetailPanel } from '@/components/members/MemberDetailPanel';
import { mockMember } from '@/__tests__/fixtures/fixtures';

// UI-01: eine Probe je Dialogklasse aus UI-SPEC S3 mit der ECHTEN Komponente.
// Menues (DropdownMenu/Select) sind bewusst nicht gesperrt.

function dialog(open: boolean) {
  return h(
    Dialog.Root,
    { open },
    h(
      Dialog.Portal,
      null,
      h(Dialog.Content, { 'aria-describedby': undefined }, h(Dialog.Title, null, 'Dialog')),
    ),
  );
}

describe('isAnyDialogOpen (UI-01)', () => {
  it('ohne Dialog -> false', () => {
    render(h('div', null, 'nichts offen'));
    expect(isAnyDialogOpen(document)).toBe(false);
  });

  it('Radix Dialog offen -> true, nach dem Schliessen -> false', () => {
    const { rerender } = render(dialog(true));
    expect(isAnyDialogOpen(document)).toBe(true);
    rerender(dialog(false));
    expect(isAnyDialogOpen(document)).toBe(false);
  });

  it('Radix AlertDialog offen -> true', () => {
    render(
      h(
        AlertDialog.Root,
        { open: true },
        h(
          AlertDialog.Portal,
          null,
          h(
            AlertDialog.Content,
            null,
            h(AlertDialog.Title, null, 'Alert'),
            h(AlertDialog.Description, null, 'Beschreibung'),
            h(AlertDialog.Cancel, null, 'Abbrechen'),
          ),
        ),
      ),
    );
    expect(document.querySelector('[role="alertdialog"][data-state="open"]')).not.toBeNull();
    expect(isAnyDialogOpen(document)).toBe(true);
  });

  it('Radix Popover offen -> true', () => {
    render(
      h(
        Popover.Root,
        { open: true },
        h(Popover.Anchor, null, 'anker'),
        h(Popover.Portal, null, h(Popover.Content, null, 'Popover-Inhalt')),
      ),
    );
    expect(isAnyDialogOpen(document)).toBe(true);
  });

  it('echtes MemberDetailPanel mit Mitglied -> true', () => {
    render(
      h(MemberDetailPanel, { member: mockMember, feeds: [], onClose: () => {}, onEdit: () => {} }),
    );
    expect(isAnyDialogOpen(document)).toBe(true);
  });

  it('echtes MemberDetailPanel ohne Mitglied (null) -> false', () => {
    render(h(MemberDetailPanel, { member: null, feeds: [], onClose: () => {}, onEdit: () => {} }));
    expect(isAnyDialogOpen(document)).toBe(false);
  });

  it('Radix DropdownMenu offen -> false (Menues sperren nicht)', () => {
    render(
      h(
        DropdownMenu.Root,
        { open: true },
        h(DropdownMenu.Trigger, null, 'Menue'),
        h(
          DropdownMenu.Portal,
          null,
          h(DropdownMenu.Content, null, h(DropdownMenu.Item, null, 'Eintrag')),
        ),
      ),
    );
    expect(document.querySelector('[role="menu"][data-state="open"]')).not.toBeNull();
    expect(isAnyDialogOpen(document)).toBe(false);
  });

  it('Selektor ist nicht leer (Guard gegen versehentliches Leeren)', () => {
    expect(OPEN_DIALOG_SELECTOR).toContain('dialog');
  });
});

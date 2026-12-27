import { describe, it, expect, vi, beforeAll } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { EventListRow } from '@/components/events/EventListRow';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import {
  getAvailableStatuses,
  EVENT_TYPE_COLORS,
  STATUS_LABELS,
  type BandEvent,
  type EventSendStatus,
} from '@/lib/api';

// UX-04 / D-05: die Naht Terminzeile -> StatusBadge -> Menü. Radix rendert das
// Menü in einem Portal, React reicht dessen Tastendrücke trotzdem an die Zeile.
// Eine Taste im Menü darf den Termin nicht öffnen.

vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: 'light', toggle: () => {}, setTheme: () => {} }),
}));

const event: BandEvent = { ...mockEvent, event_type: 'Gig', status: 'TENTATIVE' };

const sendStatus: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  recipients: [],
  method: null,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
};

function renderRow() {
  const onEdit = vi.fn();
  const onStatusChange = vi.fn();
  render(
    <EventListRow
      event={event}
      onEdit={onEdit}
      onStatusChange={onStatusChange}
      sendStatus={sendStatus}
    />,
  );
  const badge = screen.getByRole('button', { name: STATUS_LABELS.TENTATIVE });
  // Die Zeile ist das äußere role="button", ihr Name enthält den Titel.
  const row = screen.getByRole('button', { name: new RegExp(event.title) });
  return { onEdit, onStatusChange, badge, row };
}

beforeAll(() => {
  // Radix positioniert das Menü mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

describe('EventListRow: Tasten auf dem Status-Badge', () => {
  it('Enter auf dem Badge öffnet nur das Menü', async () => {
    const { badge, onEdit } = renderRow();
    const user = userEvent.setup();

    badge.focus();
    await user.keyboard('{Enter}');

    expect(await screen.findByRole('menu')).toBeInTheDocument();
    expect(onEdit).not.toHaveBeenCalled();
  });

  it.each([
    ['Enter', '{Enter}'],
    ['Leertaste', ' '],
  ])('%s im Menü ändert nur den Status, genau einmal', async (_name, key) => {
    const { badge, onEdit, onStatusChange } = renderRow();
    const user = userEvent.setup();
    const expected = getAvailableStatuses('Gig', 'TENTATIVE')[1];

    badge.focus();
    await user.keyboard('{Enter}');
    await screen.findByRole('menu');
    // Das Öffnen prüft der Fall davor; hier zählt nur die Taste im Menü.
    onEdit.mockClear();
    await user.keyboard('{ArrowDown}');
    await user.keyboard(key);

    expect(onStatusChange).toHaveBeenCalledTimes(1);
    expect(onStatusChange).toHaveBeenCalledWith(event.id, expected);
    expect(onEdit).not.toHaveBeenCalled();
  });
});

// Eine gehaltene Taste wiederholt sich. Ohne Schutz öffnet sie das Menü, wählt ohne
// Rückfrage den ersten Status und öffnet wieder.
describe('EventListRow: gehaltene Tasten am Status-Badge', () => {
  /** Die Wiederholung geht an das Element, das gerade den Fokus hat. */
  const holdKey = (key: string) => {
    for (let i = 0; i < 3; i += 1) {
      fireEvent.keyDown(document.activeElement!, { key, repeat: true });
    }
  };
  const focusedItem = (index: number) =>
    waitFor(() => expect(screen.getAllByRole('menuitem')[index]).toHaveFocus());

  async function openWith(key: string, badge: HTMLElement) {
    badge.focus();
    fireEvent.keyDown(badge, { key });
    await focusedItem(0);
  }

  it.each([
    ['Enter', 'Enter'],
    ['Leertaste', ' '],
  ])('%s gehalten: öffnet das Menü und wählt nichts', async (_name, key) => {
    const { badge, onStatusChange, onEdit } = renderRow();

    await openWith(key, badge);
    holdKey(key);

    expect(onStatusChange).not.toHaveBeenCalled();
    expect(screen.getByRole('menu')).toBeInTheDocument();
    expect(onEdit).not.toHaveBeenCalled();
  });

  it.each([
    ['Enter', 'Enter'],
    ['Leertaste', ' '],
  ])('%s nach der Auswahl gehalten: eine Änderung, Menü bleibt zu', async (_name, key) => {
    const { badge, onStatusChange, onEdit } = renderRow();

    await openWith(key, badge);
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowDown' });
    await focusedItem(1);
    fireEvent.keyDown(document.activeElement!, { key });
    await waitFor(() => expect(badge).toHaveFocus());
    holdKey(key);

    expect(onStatusChange).toHaveBeenCalledTimes(1);
    expect(onStatusChange).toHaveBeenCalledWith(
      event.id,
      getAvailableStatuses('Gig', 'TENTATIVE')[1],
    );
    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
    expect(onEdit).not.toHaveBeenCalled();
  });

  it('gehaltene Pfeiltaste wandert weiter durch das Menü', async () => {
    const { badge } = renderRow();

    await openWith('Enter', badge);
    fireEvent.keyDown(document.activeElement!, { key: 'ArrowDown', repeat: true });

    await focusedItem(1);
  });
});

describe('EventListRow: Zeile selbst', () => {
  it.each([
    ['Enter', '{Enter}'],
    ['Leertaste', ' '],
  ])('%s auf der Zeile öffnet den Termin genau einmal', async (_name, key) => {
    const { row, onEdit } = renderRow();
    const user = userEvent.setup();

    row.focus();
    await user.keyboard(key);

    expect(onEdit).toHaveBeenCalledTimes(1);
    expect(onEdit).toHaveBeenCalledWith(event);
  });

  it('Mausklick auf den Titel öffnet den Termin genau einmal', async () => {
    const { onEdit } = renderRow();
    const user = userEvent.setup();

    await user.click(screen.getByText(event.title));

    expect(onEdit).toHaveBeenCalledTimes(1);
  });
});

describe('EventListRow: Termintyp-Marke', () => {
  it('hat neutrale Schrift auf dem bisherigen Farbton', () => {
    renderRow();
    const label = screen.getByText(event.event_type);
    const expected = document.createElement('span');
    expected.style.backgroundColor = `${EVENT_TYPE_COLORS.Gig}20`;

    expect(expected.style.backgroundColor).not.toBe('');
    expect(label.style.backgroundColor).toBe(expected.style.backgroundColor);
    expect(label.style.color).toBe('');
    expect(label).toHaveClass('text-foreground');
  });
});

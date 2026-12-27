import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { StatusBadge } from '@/components/events/StatusBadge';
import { contrastRatio } from '@/__tests__/helpers/contrast';
import {
  getAvailableStatuses,
  getStatusColor,
  STATUS_LABELS,
  type EventStatus,
  type EventType,
} from '@/lib/api';

// UX-03 / UX-04: Das Statusmenü muss per Tastatur bedienbar sein, der gewählte
// Eintrag sichtbar und die Schrift auf jeder Statusfarbe lesbar.

const themeHolder = vi.hoisted(() => ({ theme: 'light' as 'light' | 'dark' }));

vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: themeHolder.theme, toggle: () => {}, setTheme: () => {} }),
}));

const ALL_STATUSES: EventStatus[] = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'];

function renderBadge(status: EventStatus = 'TENTATIVE', eventType: EventType = 'Gig') {
  const onStatusChange = vi.fn();
  render(<StatusBadge status={status} eventType={eventType} onStatusChange={onStatusChange} />);
  const button = screen.getByRole('button', { name: STATUS_LABELS[status] });
  return { button, onStatusChange };
}

/** Schriftfarbe aus den Klassen des Auslösers; unbekannt oder mehrdeutig wirft. */
function textColorOf(element: HTMLElement): string {
  const colors = element.className.split(/\s+/).flatMap((cls) => {
    if (cls === 'text-white') return ['#ffffff'];
    if (cls === 'text-black') return ['#000000'];
    const arbitrary = /^text-\[(#[0-9a-f]+)\]$/i.exec(cls);
    return arbitrary ? [arbitrary[1]] : [];
  });
  if (colors.length !== 1) {
    throw new Error(`Genau eine Schriftfarbe erwartet, Klassen: "${element.className}"`);
  }
  return colors[0];
}

async function openWithKeyboard() {
  const user = userEvent.setup();
  await user.tab();
  await user.keyboard('{Enter}');
  await screen.findByRole('menu');
  return user;
}

beforeAll(() => {
  // Radix positioniert das Menü mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  themeHolder.theme = 'light';
});

describe('StatusBadge: Tastatur', () => {
  it('Tab, Enter, Pfeil runter und Enter wählen genau den zweiten Eintrag, genau einmal', async () => {
    const { button, onStatusChange } = renderBadge();

    const user = userEvent.setup();
    await user.tab();
    expect(button).toHaveFocus();
    await user.keyboard('{Enter}');
    await screen.findByRole('menu');
    await user.keyboard('{ArrowDown}{Enter}');

    expect(onStatusChange).toHaveBeenCalledTimes(1);
    expect(onStatusChange).toHaveBeenCalledWith(getAvailableStatuses('Gig', 'TENTATIVE')[1]);
  });

  it('hebt immer genau einen Eintrag sichtbar hervor, Pfeil runter geht zum Nachbarn', async () => {
    renderBadge();
    const user = await openWithKeyboard();

    for (const index of [0, 1]) {
      const items = screen.getAllByRole('menuitem');
      await waitFor(() => expect(items[index]).toHaveAttribute('data-highlighted'));
      const highlighted = items.filter((item) => item.hasAttribute('data-highlighted'));
      expect(highlighted).toEqual([items[index]]);
      expect(highlighted[0]).toHaveClass(
        'data-[highlighted]:bg-accent',
        'data-[highlighted]:text-accent-foreground',
      );
      await user.keyboard('{ArrowDown}');
    }
  });

  it('zeigt die Einträge in der Reihenfolge von getAvailableStatuses', async () => {
    renderBadge();
    await openWithKeyboard();

    expect(screen.getAllByRole('menuitem').map((item) => item.textContent)).toEqual(
      getAvailableStatuses('Gig', 'TENTATIVE').map((s) => STATUS_LABELS[s]),
    );
  });

  it('ist bei „Abgesagt“ deaktiviert und öffnet per Enter kein Menü', async () => {
    const { button } = renderBadge('CANCELLED');
    expect(button).toBeDisabled();

    const user = userEvent.setup();
    await user.tab();
    button.focus();
    await user.keyboard('{Enter}');

    expect(screen.queryByRole('menu')).not.toBeInTheDocument();
  });
});

describe('StatusBadge: Lesbarkeit', () => {
  const cases = (['light', 'dark'] as const).flatMap((theme) =>
    ALL_STATUSES.map((status) => ({ theme, status })),
  );

  it.each(cases)('$status, $theme: Schrift mindestens 4,5:1', ({ theme, status }) => {
    themeHolder.theme = theme;
    const { button } = renderBadge(status);

    const ratio = contrastRatio(textColorOf(button), getStatusColor(status, theme === 'dark'));

    expect(ratio).toBeGreaterThanOrEqual(4.5);
  });

  it.each(ALL_STATUSES)('%s: keine Abschwächung beim Überfahren', (status) => {
    const { button } = renderBadge(status);

    expect(button.className).not.toMatch(/hover:opacity/);
  });
});

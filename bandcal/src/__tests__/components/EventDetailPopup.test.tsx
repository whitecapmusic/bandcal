import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import { EventDetailPopup } from '@/components/events/EventDetailPopup';
import { contrastRatio } from '@/__tests__/helpers/contrast';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import { getStatusColor, STATUS_LABELS, type EventStatus } from '@/lib/api';

// UX-03 / D-09 / D-10: Der Status im Termin-Popup nutzt dieselbe Schriftregel
// wie das Badge der Liste und ist auf jeder Statusfarbe lesbar.

const themeHolder = vi.hoisted(() => ({ theme: 'light' as 'light' | 'dark' }));

vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: themeHolder.theme, toggle: () => {}, setTheme: () => {} }),
}));

const ALL_STATUSES: EventStatus[] = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'];

function renderPopup(status: EventStatus) {
  const noop = () => {};
  render(
    <EventDetailPopup
      event={{ ...mockEvent, event_type: 'Gig', status }}
      anchorEl={document.body}
      onClose={noop}
      onEdit={noop}
      onRequestSend={noop}
      onRequestCancel={noop}
    />,
  );
}

/** Schriftfarbe aus den Klassen; unbekannt oder mehrdeutig wirft. */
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

beforeAll(() => {
  // Radix positioniert das Popover mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  themeHolder.theme = 'light';
});

describe('EventDetailPopup: Lesbarkeit', () => {
  const cases = (['light', 'dark'] as const).flatMap((theme) =>
    ALL_STATUSES.map((status) => ({ theme, status })),
  );

  it.each(cases)('$status, $theme: Schrift mindestens 4,5:1', ({ theme, status }) => {
    themeHolder.theme = theme;
    renderPopup(status);
    const badge = screen.getByText(STATUS_LABELS[status]);
    const expected = document.createElement('span');
    expected.style.backgroundColor = getStatusColor(status, theme === 'dark');

    expect(badge.style.backgroundColor).toBe(expected.style.backgroundColor);
    const ratio = contrastRatio(textColorOf(badge), getStatusColor(status, theme === 'dark'));
    expect(ratio).toBeGreaterThanOrEqual(4.5);
  });

  it('der Knopf „Absage“ trägt die Schrift für die Gefahrenfläche', () => {
    renderPopup('CANCELLED');
    const button = screen.getByRole('button', { name: 'Absage' });

    expect(button).toHaveClass('bg-destructive', 'text-destructive-foreground');
    expect(button).not.toHaveClass('text-white');
  });

  it('der Schließen-Knopf wechselt beim Überfahren auf die Akzent-Schrift', () => {
    renderPopup('TENTATIVE');
    const button = screen.getByRole('button', { name: 'Schließen' });

    expect(button).toHaveClass('hover:bg-accent', 'hover:text-accent-foreground');
    expect(button).not.toHaveClass('hover:text-foreground');
  });
});

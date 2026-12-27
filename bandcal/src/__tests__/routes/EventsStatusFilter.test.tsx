import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import Events from '@/routes/Events';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import { contrastRatio } from '@/__tests__/helpers/contrast';
import { STATUS_LABELS } from '@/lib/api';

// UX-03: Der ausgewählte Status-Filter bleibt auf seiner Statusfarbe lesbar (D-10),
// gemessen an dem, was die Seite tatsächlich rendert.

const settings = vi.hoisted(() => ({ theme: 'light' }));

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false, caldavSyncError: null }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: { ...mockSettings, theme: settings.theme },
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listEvents: () => Promise.resolve([]),
      listBlockers: () => Promise.resolve([]),
      listMembers: () => Promise.resolve([]),
      getEventMembersBatch: () => Promise.resolve({}),
      getConflictsForEvents: () => Promise.resolve([]),
      getSendStatusesBatch: () => Promise.resolve({}),
    },
  };
});

/** `rgb(r, g, b)`, wie jsdom eine Inline-Farbe zurückgibt. */
function rgb(value: string): [number, number, number] {
  const parts = /^rgb\((\d+), (\d+), (\d+)\)$/.exec(value);
  if (!parts) throw new Error(`Keine deckende Farbe: "${value}"`);
  return [Number(parts[1]), Number(parts[2]), Number(parts[3])];
}

/** Die eine Schriftfarbklasse ohne Variante; Größenklassen wie `text-xs` zählen nicht. */
function textColor(element: HTMLElement): string {
  const colors = [...element.classList].flatMap((name) => {
    if (name === 'text-white') return ['#ffffff'];
    if (name === 'text-black') return ['#000000'];
    const hex = /^text-\[(#[0-9a-f]+)\]$/i.exec(name);
    return hex ? [hex[1]] : [];
  });
  expect(colors).toHaveLength(1);
  return colors[0];
}

beforeEach(() => {
  document.documentElement.classList.remove('dark');
});

describe.each(['light', 'dark'])('Status-Filter, Theme %s', (theme) => {
  it.each(Object.values(STATUS_LABELS))('„%s“ ausgewählt: mindestens 4,5:1', async (label) => {
    settings.theme = theme;
    render(
      <MemoryRouter>
        <Events />
      </MemoryRouter>,
    );
    const group = await screen.findByRole('group', { name: 'Status-Filter' });
    const chip = within(group).getByRole('button', { name: label });

    const ratio = contrastRatio(textColor(chip), rgb(chip.style.backgroundColor));
    expect(ratio).toBeGreaterThanOrEqual(4.5);
    // Überfahren ändert an der Schrift nichts.
    expect([...chip.classList].filter((name) => /hover:text-/.test(name))).toEqual([]);
  });
});

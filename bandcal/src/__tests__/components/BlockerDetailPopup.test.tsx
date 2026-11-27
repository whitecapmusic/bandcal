import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, within } from '@testing-library/react';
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

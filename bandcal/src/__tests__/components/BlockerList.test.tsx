import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, within } from '@testing-library/react';
import { BlockerList } from '@/components/blockers/BlockerList';
import { mockBlocker, mockMember } from '@/__tests__/fixtures/fixtures';
import type { Blocker, BlockerSeriesScope } from '@/lib/api';

// Haus-Idiom (CalDavSection.test.tsx:37-39): vi.mock('sonner'), damit
// showApiError im Scope-Fehlerfall (Fall 6) keinen echten Toast rendert.
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));

const mockGetBlockerSeriesScope = vi.fn();
const mockDeleteBlocker = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getBlockerSeriesScope: (...args: unknown[]) =>
        mockGetBlockerSeriesScope(...args) as Promise<unknown>,
      deleteBlocker: (...args: unknown[]) => mockDeleteBlocker(...args) as Promise<unknown>,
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

const legacyFeedBlocker: Blocker = {
  ...mockBlocker,
  id: 8,
  member_id: 1,
  title: 'Alter Feed-Termin',
  source: 'feed',
  deletable: 1,
  recurrence_group_id: null,
  feed_uid: 'legacy-uid',
};

const liveFeedBlocker: Blocker = {
  ...mockBlocker,
  id: 9,
  member_id: 1,
  title: 'Live Feed-Termin',
  source: 'feed',
  deletable: 0,
  recurrence_group_id: null,
  feed_uid: 'live-uid',
};

const FALLBACK_TEXT =
  'Dieser Blocker gehört zu einer Wiederholungsserie. Der Umfang konnte nicht ermittelt werden. Bitte wähle, ob nur dieser Termin, alle Termine dieses Mitglieds oder die Termine aller Mitglieder gelöscht werden sollen.';

function renderList(blockers: Blocker[]) {
  render(
    <BlockerList
      blockers={blockers}
      members={[mockMember]}
      memberColorMap={{ 1: '#3B82F6' }}
      memberFilter={null}
      onMemberFilterChange={vi.fn()}
      includePast={false}
      onIncludePastChange={vi.fn()}
      onEdit={vi.fn()}
      onDeleted={vi.fn()}
    />,
  );
}

/** Zeile per Titel aufklappen und ueber den Row-Button "Löschen" den Dialog oeffnen. */
async function openDeleteDialogFor(title: string) {
  fireEvent.click(screen.getByRole('button', { name: new RegExp(title) }));
  fireEvent.click(screen.getByRole('button', { name: 'Löschen' }));
  return screen.findByRole('alertdialog');
}

describe('BlockerList — Serien-Lösch-Dialog (D-03/C2, Runde 4/5)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockDeleteBlocker.mockResolvedValue(undefined);
  });

  it('zeigt Umfangs-Description und drei Buttons bei mehreren Mitgliedern', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 3, totalCount: 6, memberCount: 2 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');

    expect(
      within(dialog).getByText(
        'Dieser Blocker gehört zu einer Wiederholungsserie. Löscht 3 Termine für dieses Mitglied oder 6 Termine für 2 Mitglieder.',
      ),
    ).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Nur diesen' })).toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Alle Wiederholungen (nur dieses Mitglied)' }),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Für alle Mitglieder löschen' }),
    ).toBeInTheDocument();
  });

  it('Nur diesen ruft deleteBlocker(id, false, false)', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 3, totalCount: 6, memberCount: 2 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Nur diesen' }));

    expect(mockDeleteBlocker).toHaveBeenCalledTimes(1);
    expect(mockDeleteBlocker).toHaveBeenCalledWith(7, false, false);
  });

  it('Alle Wiederholungen (nur dieses Mitglied) ruft deleteBlocker(id, true, false)', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 3, totalCount: 6, memberCount: 2 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');
    fireEvent.click(
      within(dialog).getByRole('button', { name: 'Alle Wiederholungen (nur dieses Mitglied)' }),
    );

    expect(mockDeleteBlocker).toHaveBeenCalledTimes(1);
    expect(mockDeleteBlocker).toHaveBeenCalledWith(7, true, false);
  });

  it('Für alle Mitglieder löschen ruft deleteBlocker(id, true, true)', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 3, totalCount: 6, memberCount: 2 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');
    fireEvent.click(within(dialog).getByRole('button', { name: 'Für alle Mitglieder löschen' }));

    expect(mockDeleteBlocker).toHaveBeenCalledTimes(1);
    expect(mockDeleteBlocker).toHaveBeenCalledWith(7, true, true);
  });

  it('Ein-Mitglied-Serie: kein dritter Button, Singular-Description', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 5, totalCount: 5, memberCount: 1 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');

    expect(
      within(dialog).getByText(
        'Dieser Blocker gehört zu einer Wiederholungsserie. Löscht 5 Termine für dieses Mitglied.',
      ),
    ).toBeInTheDocument();
    expect(within(dialog).queryByText('Für alle Mitglieder löschen')).toBeNull();
    expect(
      within(dialog).getByRole('button', { name: 'Alle Wiederholungen (nur dieses Mitglied)' }),
    ).toBeInTheDocument();
  });

  it('Scope-Fehler: Fallback-Text und drei Buttons', async () => {
    mockGetBlockerSeriesScope.mockRejectedValueOnce('Netzwerkfehler');
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');

    expect(within(dialog).getByText(FALLBACK_TEXT)).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: 'Nur diesen' })).toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Alle Wiederholungen (nur dieses Mitglied)' }),
    ).toBeInTheDocument();
    expect(
      within(dialog).getByRole('button', { name: 'Für alle Mitglieder löschen' }),
    ).toBeInTheDocument();

    fireEvent.click(within(dialog).getByRole('button', { name: 'Nur diesen' }));
    expect(mockDeleteBlocker).toHaveBeenCalledWith(7, false, false);
  });

  it('Letzte Serien-Instanz: nur Nur-diesen-Button', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 1, totalCount: 1, memberCount: 1 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');

    expect(
      within(dialog).getByText(
        'Dieser Blocker gehört zu einer Wiederholungsserie. Löscht 1 Termin für dieses Mitglied.',
      ),
    ).toBeInTheDocument();
    expect(
      within(dialog).queryByRole('button', { name: 'Alle Wiederholungen (nur dieses Mitglied)' }),
    ).toBeNull();
    expect(
      within(dialog).queryByRole('button', { name: 'Für alle Mitglieder löschen' }),
    ).toBeNull();

    fireEvent.click(within(dialog).getByRole('button', { name: 'Nur diesen' }));
    expect(mockDeleteBlocker).toHaveBeenCalledWith(7, false, false);
  });

  it('Legacy-Feed-Blocker: Löschen ohne Bearbeiten, live Feed ohne Aktionen', async () => {
    renderList([legacyFeedBlocker, liveFeedBlocker]);

    // Legacy-Zeile (deletable === 1, source === 'feed')
    fireEvent.click(screen.getByRole('button', { name: /Alter Feed-Termin/ }));
    expect(screen.getByRole('button', { name: 'Löschen' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Bearbeiten' })).toBeNull();
    expect(screen.getByText(/Aus einem früheren Feed importiert/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Löschen' }));
    const dialog = await screen.findByRole('alertdialog');
    expect(
      within(dialog).getByText(
        'Der Blocker wird gelöscht. Du kannst das 10 Sekunden lang rückgängig machen.',
      ),
    ).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole('button', { name: 'Löschen' }));
    expect(mockDeleteBlocker).toHaveBeenCalledWith(8, false, false);

    // Legacy-Zeile wieder einklappen, damit ihr Row-Button die folgende Live-Feed-
    // Pruefung nicht kontaminiert (der Delete-Mock entfernt die Zeile in diesem
    // Test nicht aus den Props -- das Item bleibt gerendert).
    fireEvent.click(screen.getByRole('button', { name: /Alter Feed-Termin/ }));

    // Live-Feed-Zeile (deletable === 0)
    fireEvent.click(screen.getByRole('button', { name: /Live Feed-Termin/ }));
    expect(screen.queryByRole('button', { name: 'Löschen' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Bearbeiten' })).toBeNull();
  });

  it('D-02: Serien-Dialog stapelt Buttons untereinander in wachsendem Umfang, Abbrechen zuletzt', async () => {
    const scope: BlockerSeriesScope = { thisMemberCount: 3, totalCount: 6, memberCount: 2 };
    mockGetBlockerSeriesScope.mockResolvedValueOnce(scope);
    renderList([seriesBlocker]);

    const dialog = await openDeleteDialogFor('Probe');

    expect(dialog.className).toContain('w-[420px]');
    const buttons = within(dialog).getAllByRole('button');
    expect(buttons.map((b) => b.textContent)).toEqual([
      'Nur diesen',
      'Alle Wiederholungen (nur dieses Mitglied)',
      'Für alle Mitglieder löschen',
      'Abbrechen',
    ]);
    for (const b of buttons) {
      expect(b.className).toContain('w-full');
    }
    // die drei Lösch-Optionen verlieren font-medium, Abbrechen bleibt neutral
    for (const b of buttons.slice(0, 3)) {
      expect(b.className).not.toContain('font-medium');
      expect(b.className).toContain('bg-destructive');
    }
    const container = buttons[0].parentElement!;
    expect(container.className).toContain('flex flex-col gap-2');
    expect(container.className).not.toContain('justify-end');
    // alle vier teilen sich denselben Container (eine Spalte)
    expect(buttons.every((b) => b.parentElement === container)).toBe(true);
  });

  it('D-02: Nicht-Serie behält die horizontale Reihe mit genau einem Löschen-Button', async () => {
    renderList([legacyFeedBlocker]);
    fireEvent.click(screen.getByRole('button', { name: /Alter Feed-Termin/ }));
    fireEvent.click(screen.getByRole('button', { name: 'Löschen' }));
    const dialog = await screen.findByRole('alertdialog');

    const buttons = within(dialog).getAllByRole('button');
    expect(buttons.map((b) => b.textContent)).toEqual(['Abbrechen', 'Löschen']);
    const container = buttons[0].parentElement!;
    expect(container.className).toContain('justify-end');
    expect(container.className).not.toContain('flex-col');
    for (const b of buttons) {
      expect(b.className).not.toContain('w-full');
    }
    // UI-SPEC: Dialog-Buttons einheitlich 400, auch die einzelne Option
    expect(buttons[1].className).not.toContain('font-medium');
  });

  it.each([
    [[legacyFeedBlocker], '1 Eintrag'],
    [[legacyFeedBlocker, liveFeedBlocker], '2 Einträge'],
  ])('Zähler (Fall %#)', (blockers, text) => {
    renderList(blockers);
    expect(screen.getByText(text)).toBeInTheDocument();
  });
});

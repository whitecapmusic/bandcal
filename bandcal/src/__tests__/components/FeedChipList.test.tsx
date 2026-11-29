import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import { FeedChipList } from '@/components/members/FeedChipList';
import type { MemberFeed } from '@/lib/api';

// FEED-09: Feed-Loeschen verlangt jetzt eine AlertDialog-Bestaetigung statt
// Sofort-Delete. Idiom (fireEvent, kein userEvent -- Haus-Konvention Runde 5)
// analog CalDavSection.test.tsx.

const mockDeleteMemberFeed = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      deleteMemberFeed: (...args: unknown[]) => mockDeleteMemberFeed(...args) as Promise<unknown>,
    },
  };
});

const mockTriggerMemberSync = vi.fn();
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({
    isSyncing: false,
    triggerMemberSync: (...args: unknown[]) => mockTriggerMemberSync(...args) as Promise<void>,
  }),
}));

const testFeed: MemberFeed = {
  id: 42,
  member_id: 1,
  url: 'https://calendar.example.com/feed.ics',
  label: 'Google Kalender privat',
  enabled: 1,
  last_synced_at: null,
  event_count: 3,
  last_error: null,
  filter_mode: 'all_day',
  empty_kept_blockers: null,
};

describe('FeedChipList — FEED-09 Löschbestätigung', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockDeleteMemberFeed.mockResolvedValue(undefined);
  });

  it('Klick auf Löschen ruft api.deleteMemberFeed NICHT sofort auf, sondern öffnet den Dialog', () => {
    render(<FeedChipList memberId={1} feeds={[testFeed]} onFeedsChanged={vi.fn()} />);

    fireEvent.click(screen.getByRole('button', { name: /Feed entfernen/i }));

    expect(mockDeleteMemberFeed).not.toHaveBeenCalled();
    expect(screen.getByText(/inkl\. importierter Sperrtermine entfernen\?/i)).toBeInTheDocument();
  });

  it('Bestätigen ruft api.deleteMemberFeed(feedId) genau einmal auf', async () => {
    const onFeedsChanged = vi.fn();
    render(<FeedChipList memberId={1} feeds={[testFeed]} onFeedsChanged={onFeedsChanged} />);

    fireEvent.click(screen.getByRole('button', { name: /Feed entfernen/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Entfernen' }));

    await waitFor(() => {
      expect(mockDeleteMemberFeed).toHaveBeenCalledTimes(1);
    });
    expect(mockDeleteMemberFeed).toHaveBeenCalledWith(42);
  });

  it('Abbrechen ruft api.deleteMemberFeed nie auf', () => {
    render(<FeedChipList memberId={1} feeds={[testFeed]} onFeedsChanged={vi.fn()} />);

    fireEvent.click(screen.getByRole('button', { name: /Feed entfernen/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Abbrechen' }));

    expect(mockDeleteMemberFeed).not.toHaveBeenCalled();
  });
});

// Phase 6 / AVL-08 / UI-SPEC S1: persistenter Amber-Hinweis unter dem Feed-Chip,
// gespeist aus MemberFeed.empty_kept_blockers (list_member_feeds).
describe('FeedChipList — Leer-Feed-Hinweis (Phase 6 S1)', () => {
  const PLURAL_12 =
    'Feed lieferte zuletzt keine Termine – 12 ältere Sperrtermine bleiben vorerst bestehen.';
  const SINGULAR =
    'Feed lieferte zuletzt keine Termine – 1 älterer Sperrtermin bleibt vorerst bestehen.';

  function renderFeed(overrides: Partial<MemberFeed>) {
    return render(
      <FeedChipList
        memberId={1}
        feeds={[{ ...testFeed, ...overrides }]}
        onFeedsChanged={vi.fn()}
      />,
    );
  }

  it('rendert den Plural-Text für empty_kept_blockers 12 an einem aktiven Feed', () => {
    renderFeed({ empty_kept_blockers: 12 });
    expect(screen.getByText(PLURAL_12)).toBeInTheDocument();
  });

  it('rendert den Singular-Text für empty_kept_blockers 1', () => {
    renderFeed({ empty_kept_blockers: 1 });
    expect(screen.getByText(SINGULAR)).toBeInTheDocument();
  });

  it('rendert nichts für null und für 0', () => {
    const { unmount } = renderFeed({ empty_kept_blockers: null });
    expect(screen.queryByText(/Feed lieferte zuletzt keine Termine/)).not.toBeInTheDocument();
    unmount();
    renderFeed({ empty_kept_blockers: 0 });
    expect(screen.queryByText(/Feed lieferte zuletzt keine Termine/)).not.toBeInTheDocument();
  });

  it('rendert nichts für einen deaktivierten Feed (enabled 0) mit 12', () => {
    renderFeed({ enabled: 0, empty_kept_blockers: 12 });
    expect(screen.queryByText(/Feed lieferte zuletzt keine Termine/)).not.toBeInTheDocument();
  });

  it('zeigt "Fehler:" (rot) und die Amber-Zeile gleichzeitig, Amber nach der Metadaten-Zeile', () => {
    renderFeed({ last_error: 'HTTP 500', empty_kept_blockers: 3 });
    const errorSpan = screen.getByText(/Fehler: HTTP 500/);
    const amber = screen.getByText(/Feed lieferte zuletzt keine Termine – 3 ältere/);
    expect(errorSpan.className).toContain('text-red-400');
    // Amber-Zeile steht in der DOM-Reihenfolge nach dem Fehler-Span (eigene Zeile, nicht verschmolzen).
    expect(
      errorSpan.compareDocumentPosition(amber) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(amber.contains(errorSpan)).toBe(false);
    expect(errorSpan.contains(amber)).toBe(false);
  });

  it('Amber-Zeile ist per Tastatur erreichbar (tabIndex 0), ohne Button, Icon aria-hidden', () => {
    renderFeed({ empty_kept_blockers: 12 });
    const row = screen.getByText(PLURAL_12).closest('div');
    expect(row).not.toBeNull();
    expect(row).toHaveAttribute('tabindex', '0');
    expect(row?.className).toContain('text-amber-700');
    expect(row?.className).toContain('dark:text-amber-300');
    // D-13: kein Button/Menü zum Löschen der behaltenen Sperrtermine
    expect(row?.querySelector('button')).toBeNull();
    const svg = row?.querySelector('svg');
    expect(svg).not.toBeNull();
    expect(svg).toHaveAttribute('aria-hidden', 'true');
  });
});

// C-WR-01: Der Sync-Button schreibt last_error / empty_kept_blockers in die DB;
// ohne onFeedsChanged bleiben Amber-Hinweis und Fehlerzeile im offenen Modal
// veraltet. Geprüft wird die Naht Button -> Hook -> Callback, nicht nur die Seiten.
describe('FeedChipList — Sync-Button aktualisiert die Feed-Daten (C-WR-01)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('ruft onFeedsChanged erst NACH dem aufgelösten triggerMemberSync genau einmal auf', async () => {
    let resolveSync!: () => void;
    mockTriggerMemberSync.mockReturnValue(
      new Promise<void>((resolve) => {
        resolveSync = resolve;
      }),
    );
    const onFeedsChanged = vi.fn();
    render(<FeedChipList memberId={7} feeds={[testFeed]} onFeedsChanged={onFeedsChanged} />);

    fireEvent.click(screen.getByRole('button', { name: /^Sync$/ }));

    expect(mockTriggerMemberSync).toHaveBeenCalledWith(7);
    expect(onFeedsChanged).not.toHaveBeenCalled();

    resolveSync();
    await waitFor(() => {
      expect(onFeedsChanged).toHaveBeenCalledTimes(1);
    });
  });
});

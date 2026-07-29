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

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({
    isSyncing: false,
    triggerMemberSync: vi.fn(),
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

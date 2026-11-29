import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, waitFor } from '@testing-library/react';
import Members from '@/routes/Members';

// C-WR-01: Die Mitgliederliste (inkl. member_feeds.empty_kept_blockers / last_error)
// wird nur beim Mount geladen. Endet ein Sync (Header, Auto-Sync), muss sie
// neu geladen werden, sonst bleibt der Amber-Hinweis veraltet.

const mockListMembers = vi.fn();
const mockListMemberFeeds = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listMembers: (...args: unknown[]) => mockListMembers(...args) as Promise<unknown>,
      listMemberFeeds: (...args: unknown[]) => mockListMemberFeeds(...args) as Promise<unknown>,
    },
  };
});

let mockIsSyncing = false;
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: mockIsSyncing }),
}));

vi.mock('@/components/members/MembersTable', () => ({ MembersTable: () => null }));
vi.mock('@/components/members/MemberModal', () => ({ MemberModal: () => null }));
vi.mock('@/components/members/MemberDetailPanel', () => ({ MemberDetailPanel: () => null }));

describe('Members — Neuladen nach Sync-Ende (C-WR-01)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockIsSyncing = false;
    mockListMembers.mockResolvedValue([{ id: 1, name: 'Max', email: 'max@test.local' }]);
    mockListMemberFeeds.mockResolvedValue([]);
  });

  it('lädt Mitglieder und Feeds beim Mount und erneut beim Übergang isSyncing true -> false', async () => {
    const { rerender } = render(<Members />);
    await waitFor(() => {
      expect(mockListMembers).toHaveBeenCalledTimes(1);
    });
    expect(mockListMemberFeeds).toHaveBeenCalledTimes(1);

    // Sync läuft: kein Neuladen mitten im Lauf.
    mockIsSyncing = true;
    rerender(<Members />);
    expect(mockListMembers).toHaveBeenCalledTimes(1);

    // Sync fertig: die Feed-Zeilen (last_error, empty_kept_blockers) neu lesen.
    mockIsSyncing = false;
    rerender(<Members />);
    await waitFor(() => {
      expect(mockListMembers).toHaveBeenCalledTimes(2);
    });
    expect(mockListMemberFeeds).toHaveBeenCalledTimes(2);
  });
});

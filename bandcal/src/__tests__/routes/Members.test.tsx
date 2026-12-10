import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, waitFor } from '@testing-library/react';
import Members from '@/routes/Members';
import type { Member } from '@/lib/api';

// C-WR-01: Die Mitgliederliste (inkl. member_feeds.empty_kept_blockers / last_error)
// wird nur beim Mount geladen. Endet ein Sync (Header, Auto-Sync), muss sie
// neu geladen werden, sonst bleibt der Amber-Hinweis veraltet.

const mockListMembers = vi.fn();
const mockListMemberFeeds = vi.fn();
const mockDeleteMember = vi.fn();

// WR-02: MembersTable ist gemockt; der Mock fängt das übergebene onDelete ein, damit
// der Test handleDelete aufrufen kann.
const tableProps = vi.hoisted(() => ({
  onDelete: undefined as ((m: Member) => Promise<void> | void) | undefined,
}));
const { mockToast } = vi.hoisted(() => ({
  mockToast: {
    error: vi.fn(),
    success: vi.fn(),
    custom: vi.fn(),
  },
}));
vi.mock('sonner', () => ({ toast: mockToast }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listMembers: (...args: unknown[]) => mockListMembers(...args) as Promise<unknown>,
      listMemberFeeds: (...args: unknown[]) => mockListMemberFeeds(...args) as Promise<unknown>,
      deleteMember: (...args: unknown[]) => mockDeleteMember(...args) as Promise<unknown>,
    },
  };
});

let mockIsSyncing = false;
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: mockIsSyncing }),
}));

vi.mock('@/components/members/MembersTable', () => ({
  MembersTable: (props: { onDelete: (m: Member) => Promise<void> | void }) => {
    tableProps.onDelete = props.onDelete;
    return null;
  },
}));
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

describe('Members — Löschsperre sichtbar (WR-02)', () => {
  const sperre =
    'Mitglied hat offene Einladungen oder Absagen in 2 Terminen. Bei laufenden Terminen das Mitglied im Termin austragen und danach „Update senden“ wählen. Bei abgesagten Terminen am Termin „Absage senden“ wählen. Danach löschen.';

  beforeEach(() => {
    vi.clearAllMocks();
    tableProps.onDelete = undefined;
    mockIsSyncing = false;
    mockListMembers.mockResolvedValue([{ id: 1, name: 'Max', email: 'max@test.local' }]);
    mockListMemberFeeds.mockResolvedValue([]);
  });

  it('zeigt die volle Sperrmeldung direkt im Toast (description), ohne Details-Toast', async () => {
    mockDeleteMember.mockRejectedValue(sperre);
    render(<Members />);
    await waitFor(() => {
      expect(tableProps.onDelete).toBeDefined();
    });

    await act(async () => {
      await tableProps.onDelete?.({ id: 1, name: 'Max', email: 'max@test.local' } as Member);
    });

    expect(mockDeleteMember).toHaveBeenCalledWith(1);
    expect(mockToast.error).toHaveBeenCalledTimes(1);
    const [title, options] = mockToast.error.mock.calls[0] as [string, { description: string }];
    expect(title).toBe('Mitglied konnte nicht gelöscht werden');
    expect(options.description).toBe(sperre);
    // showApiError würde wegen Länge und Klammer/Doppelpunkt den Details-Toast nehmen.
    expect(mockToast.custom).not.toHaveBeenCalled();
  });
});

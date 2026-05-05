import { forwardRef, useImperativeHandle, useRef, useState } from 'react';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { AlertDialog } from 'radix-ui';
import { type Blocker, type Member, api } from '@/lib/api';
import { BlockerListRow } from './BlockerListRow';
import { showApiError } from '@/lib/errors';

export interface BlockerListHandle {
  scrollToDate: (date: Date) => void;
}

interface BlockerListProps {
  blockers: Blocker[];
  members: Member[];
  memberColorMap: Record<number, string>;
  memberFilter: number | null;
  onMemberFilterChange: (memberId: number | null) => void;
  includePast: boolean;
  onIncludePastChange: (value: boolean) => void;
  onBlockerClick: (blocker: Blocker, el: HTMLElement) => void;
  onDeleted?: () => void;
}

type GroupedBlockers = Array<{ dateKey: string; dateLabel: string; blockers: Blocker[] }>;

function groupBlockersByDate(blockers: Blocker[]): GroupedBlockers {
  const groups = new Map<string, Blocker[]>();

  for (const blocker of blockers) {
    try {
      const dateKey = format(parseLocalISO(blocker.start_at), 'yyyy-MM-dd');
      if (!groups.has(dateKey)) {
        groups.set(dateKey, []);
      }
      groups.get(dateKey)!.push(blocker);
    } catch {
      // skip invalid dates
    }
  }

  // Sort by date ascending
  const sorted = Array.from(groups.entries()).sort(([a], [b]) => a.localeCompare(b));

  return sorted.map(([dateKey, dayBlockers]) => {
    // [FE-BUG-04 / D-10] Render-Pfad: dateKey aus format(...) — sollte nie kaputt sein,
    // aber guard als Sicherheitsnetz.
    let dateLabel = dateKey;
    try {
      const date = parseLocalISO(dateKey);
      dateLabel = format(date, 'EEEE, dd.MM.yyyy', { locale: de });
    } catch {
      /* korrupter dateKey — Fallback auf Rohstring */
    }
    return { dateKey, dateLabel, blockers: dayBlockers };
  });
}

export const BlockerList = forwardRef<BlockerListHandle, BlockerListProps>(function BlockerList(
  {
    blockers,
    members,
    memberColorMap,
    memberFilter,
    onMemberFilterChange,
    includePast,
    onIncludePastChange,
    onBlockerClick,
    onDeleted,
  },
  ref,
) {
  const scrollContainerRef = useRef<HTMLDivElement>(null);

  // Delete confirmation state
  const [deleteTarget, setDeleteTarget] = useState<Blocker | null>(null);
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);

  useImperativeHandle(ref, () => ({
    scrollToDate(date: Date) {
      const dateKey = format(date, 'yyyy-MM-dd');
      const container = scrollContainerRef.current;
      if (!container) return;
      const el = container.querySelector(`[data-date="${dateKey}"]`);
      if (el) {
        el.scrollIntoView({ behavior: 'smooth', block: 'start' });
      }
    },
  }));

  const groups = groupBlockersByDate(blockers);

  function getMemberName(memberId: number): string {
    return members.find((m) => m.id === memberId)?.name ?? 'Unbekannt';
  }

  function handleEdit(blocker: Blocker) {
    // Surface to parent via the popup click pattern (click the blocker = open detail popup → edit)
    // Here we directly trigger parent edit by calling onBlockerClick with a synthetic element
    // Actually, parent wires edit through BlockerDetailPopup → onEdit
    // For list row edit, we need a direct path. We'll use a dummy element approach:
    const dummy = document.createElement('span');
    dummy.style.position = 'fixed';
    dummy.style.top = '50%';
    dummy.style.left = '50%';
    document.body.appendChild(dummy);
    onBlockerClick(blocker, dummy);
    // Remove after short delay (popup will position itself)
    setTimeout(() => document.body.removeChild(dummy), 100);
  }

  function handleDeleteRequest(blocker: Blocker) {
    setDeleteTarget(blocker);
    setDeleteConfirmOpen(true);
  }

  async function handleDeleteConfirm(deleteSeries: boolean) {
    if (!deleteTarget) return;
    try {
      await api.deleteBlocker(deleteTarget.id, deleteSeries);
      setDeleteConfirmOpen(false);
      setDeleteTarget(null);
      onDeleted?.();
    } catch (err) {
      showApiError(err, 'Blocker konnte nicht geloescht werden');
    }
  }

  const activeMembers = members.filter((m) => m.active === 1);

  return (
    <div className="flex flex-col h-full">
      {/* List header / filters */}
      <div className="flex items-center gap-2 px-3 py-2 border-b border-border shrink-0 flex-wrap">
        {/* Member filter dropdown */}
        <select
          value={memberFilter ?? ''}
          onChange={(e) => {
            const v = e.target.value;
            onMemberFilterChange(v === '' ? null : Number(v));
          }}
          aria-label="Mitglied filtern"
          className="text-xs rounded border border-input bg-background px-2 py-1 focus:outline-none focus:ring-1 focus:ring-ring"
        >
          <option value="">Alle Mitglieder</option>
          {activeMembers.map((m) => (
            <option key={m.id} value={m.id}>
              {m.name}
            </option>
          ))}
        </select>

        {/* Past toggle */}
        <button
          type="button"
          onClick={() => onIncludePastChange(!includePast)}
          className={`text-xs px-2 py-1 rounded border transition-colors ${
            includePast
              ? 'border-primary bg-primary/10 text-primary'
              : 'border-border text-muted-foreground hover:text-foreground hover:bg-accent'
          }`}
        >
          {includePast ? 'Vergangene aus' : 'Vergangene ein'}
        </button>

        {/* Count badge */}
        <span className="ml-auto text-xs text-muted-foreground">
          {blockers.length} Eintr{blockers.length === 1 ? 'ag' : 'age'}
        </span>
      </div>

      {/* Scrollable list */}
      <div ref={scrollContainerRef} className="flex-1 overflow-y-auto">
        {groups.length === 0 ? (
          <div className="flex items-center justify-center h-full text-sm text-muted-foreground p-4 text-center">
            Keine Sperrtermine gefunden.
          </div>
        ) : (
          groups.map(({ dateKey, dateLabel, blockers: dayBlockers }) => (
            <div key={dateKey}>
              {/* Sticky date header */}
              <div
                data-date={dateKey}
                className="sticky top-0 z-10 bg-muted/90 backdrop-blur-sm px-3 py-1.5 text-xs font-semibold text-muted-foreground border-b border-border capitalize"
              >
                {dateLabel}
              </div>

              {/* Blockers for this date */}
              {dayBlockers.map((blocker) => (
                <BlockerListRow
                  key={blocker.id}
                  blocker={blocker}
                  memberName={getMemberName(blocker.member_id)}
                  memberColor={memberColorMap[blocker.member_id] ?? '#6B7280'}
                  onEdit={handleEdit}
                  onDelete={handleDeleteRequest}
                />
              ))}
            </div>
          ))
        )}
      </div>

      {/* Delete confirmation dialog */}
      <AlertDialog.Root open={deleteConfirmOpen} onOpenChange={setDeleteConfirmOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
          <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[400px] rounded-lg border border-border bg-card p-6 shadow-xl">
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Blocker löschen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              {deleteTarget?.recurrence_group_id
                ? 'Dieser Blocker gehört zu einer Wiederholungsserie. Möchten Sie nur diesen Blocker oder alle Wiederholungen löschen?'
                : 'Der Blocker wird dauerhaft gelöscht. Diese Aktion kann nicht rückgängig gemacht werden.'}
            </AlertDialog.Description>
            <div className="flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                >
                  Abbrechen
                </button>
              </AlertDialog.Cancel>
              {deleteTarget?.recurrence_group_id ? (
                <>
                  <button
                    type="button"
                    onClick={() => void handleDeleteConfirm(false)}
                    className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors"
                  >
                    Nur diesen
                  </button>
                  <button
                    type="button"
                    onClick={() => void handleDeleteConfirm(true)}
                    className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors"
                  >
                    Alle Wiederholungen
                  </button>
                </>
              ) : (
                <AlertDialog.Action asChild>
                  <button
                    type="button"
                    onClick={() => void handleDeleteConfirm(false)}
                    className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors"
                  >
                    Löschen
                  </button>
                </AlertDialog.Action>
              )}
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </div>
  );
});

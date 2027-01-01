import {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from 'react';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { AlertDialog } from 'radix-ui';
import { type Blocker, type BlockerSeriesScope, type Member, api } from '@/lib/api';
import { BlockerListRow } from './BlockerListRow';
import { showApiError } from '@/lib/errors';
import { seriesScopeDescription } from './seriesScopeDescription';
import { cn } from '@/lib/utils';
import { offerBlockerUndo } from '@/lib/blockerUndo';
import { UNDO_MS } from '@/lib/pendingDeletes';
import { EmptyState } from '@/components/EmptyState';
import { LoadError } from '@/components/LoadError';

export interface BlockerListHandle {
  scrollToDate: (date: Date) => void;
  /** Scrollt zur Zeile, klappt sie auf und fokussiert sie. `false`, wenn es sie nicht gibt. */
  revealBlocker: (id: number) => boolean;
}

interface BlockerListProps {
  blockers: Blocker[];
  members: Member[];
  memberColorMap: Record<number, string>;
  memberFilter: number | null;
  onMemberFilterChange: (memberId: number | null) => void;
  includePast: boolean;
  onIncludePastChange: (value: boolean) => void;
  onEdit: (blocker: Blocker) => void;
  onDeleted?: () => void;
  /** Gesetzt, wenn das letzte Laden gescheitert ist. */
  onRetryLoad?: () => void;
}

type GroupedBlockers = Array<{ dateKey: string; dateLabel: string; blockers: Blocker[] }>;

function groupBlockersByDate(blockers: Blocker[]): GroupedBlockers {
  // Pro Tag: erstes geparstes Startdatum behalten, damit das Label ohne zweiten
  // parseLocalISO-Aufruf (und ohne Z-Warnung auf dem dateKey) entsteht.
  const groups = new Map<string, { date: Date; blockers: Blocker[] }>();

  for (const blocker of blockers) {
    try {
      const start = parseLocalISO(blocker.start_at);
      const dateKey = format(start, 'yyyy-MM-dd');
      const group = groups.get(dateKey);
      if (group) {
        group.blockers.push(blocker);
      } else {
        groups.set(dateKey, { date: start, blockers: [blocker] });
      }
    } catch {
      // skip invalid dates
    }
  }

  // Sort by date ascending
  const sorted = Array.from(groups.entries()).sort(([a], [b]) => a.localeCompare(b));

  return sorted.map(([dateKey, { date, blockers: dayBlockers }]) => {
    // [FE-BUG-04 / D-10] Render-Pfad: guard als Sicherheitsnetz, Fallback auf den Rohstring.
    let dateLabel = dateKey;
    try {
      dateLabel = format(date, 'EEEE, dd.MM.yyyy', { locale: de });
    } catch {
      /* korruptes Datum — Fallback auf Rohstring */
    }
    return { dateKey, dateLabel, blockers: dayBlockers };
  });
}

// PERF-04: memo + stabile Props (Sperrtermine) -> kein Re-Render beim Monatswechsel.
export const BlockerList = memo(
  forwardRef<BlockerListHandle, BlockerListProps>(function BlockerList(
    {
      blockers,
      members,
      memberColorMap,
      memberFilter,
      onMemberFilterChange,
      includePast,
      onIncludePastChange,
      onEdit,
      onDeleted,
      onRetryLoad,
    },
    ref,
  ) {
    const scrollContainerRef = useRef<HTMLDivElement>(null);
    const memberSelectRef = useRef<HTMLSelectElement>(null);

    // Delete confirmation state
    const [deleteTarget, setDeleteTarget] = useState<Blocker | null>(null);
    const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
    // D-03/C2: Umfangs-Vorschau fuer den Serien-Loesch-Dialog + Request-Guard
    // gegen veraltete Antworten bei schnellem Zielwechsel (Runde 4, Luecke 3).
    const [seriesScope, setSeriesScope] = useState<BlockerSeriesScope | null>(null);
    const scopeReqRef = useRef(0);
    // Ein neuer `token` klappt die Zeile auf, auch wenn es dieselbe wie vorher ist.
    const [revealed, setRevealed] = useState<{ id: number; token: number } | null>(null);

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
      revealBlocker(id: number) {
        const row = scrollContainerRef.current?.querySelector<HTMLElement>(
          `[data-list-blocker-id="${id}"]`,
        );
        if (!row) return false;
        // Ohne Animation, damit reduzierte Bewegung keine Sonderregel braucht.
        row.scrollIntoView({ block: 'center' });
        row.querySelector('button')?.focus({ preventScroll: true });
        setRevealed((prev) => ({ id, token: (prev?.token ?? 0) + 1 }));
        return true;
      },
    }));

    // Erst nach dem Aufklappen: Bei den letzten Zeilen lägen die Details sonst unter dem Rand.
    useEffect(() => {
      if (!revealed) return;
      scrollContainerRef.current
        ?.querySelector(`[data-list-blocker-id="${revealed.id}"]`)
        ?.scrollIntoView({ block: 'nearest' });
    }, [revealed]);

    const groups = useMemo(() => groupBlockersByDate(blockers), [blockers]);

    const memberNameById = useMemo(() => {
      const map = new Map<number, string>();
      for (const m of members) map.set(m.id, m.name);
      return map;
    }, [members]);

    // Stabile Identitaet, damit memo(BlockerListRow) bei Dialog-State-Aenderungen greift.
    const handleDeleteRequest = useCallback(async (blocker: Blocker) => {
      const myReq = ++scopeReqRef.current;
      setSeriesScope(null); // nie Counts eines vorherigen Ziels stehen lassen
      if (blocker.recurrence_group_id) {
        let scope: BlockerSeriesScope | null = null;
        try {
          scope = await api.getBlockerSeriesScope(blocker.id);
        } catch (err) {
          showApiError(err, 'Serienumfang konnte nicht ermittelt werden');
        }
        if (myReq !== scopeReqRef.current) return; // out-of-order-Antwort: veralteter Klick, komplett verwerfen
        setSeriesScope(scope);
      }
      setDeleteTarget(blocker);
      setDeleteConfirmOpen(true);
    }, []);

    async function handleDeleteConfirm(deleteSeries: boolean, allMembers: boolean) {
      if (!deleteTarget) return;
      try {
        const rows = await api.deleteBlocker(deleteTarget.id, deleteSeries, allMembers);
        offerBlockerUndo(rows, memberNameById, () => onDeleted?.());
        setDeleteConfirmOpen(false);
        setDeleteTarget(null);
        onDeleted?.();
      } catch (err) {
        showApiError(err, 'Blocker konnte nicht gelöscht werden');
      }
    }

    const activeMembers = members.filter((m) => m.active === 1);
    // D-22: Nach einem gescheiterten Laden ist „keine Zeile“ nicht bekannt, auch nicht als Zahl.
    const retryEmptyList = blockers.length === 0 ? onRetryLoad : undefined;

    function resetFilters() {
      // Vor dem Umschalten: Der Knopf verschwindet und nähme den Fokus mit.
      memberSelectRef.current?.focus();
      onMemberFilterChange(null);
      onIncludePastChange(true);
    }

    // D-02: bei zwei oder mehr Lösch-Optionen (Serie) stehen die Buttons untereinander,
    // Reihenfolge nach wachsendem Umfang, Abbrechen zuletzt (Radix fokussiert Cancel trotzdem).
    const isSeriesTarget = Boolean(deleteTarget?.recurrence_group_id);
    const showThisMemberOption = seriesScope === null || seriesScope.thisMemberCount > 1;
    const showAllMembersOption = seriesScope === null || seriesScope.memberCount > 1;
    const stackedDeleteOptions = isSeriesTarget && (showThisMemberOption || showAllMembersOption);
    const deleteOptionClass = cn(
      'px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm hover:bg-destructive/90 transition-colors',
      stackedDeleteOptions && 'w-full',
    );
    const cancelButton = (
      <AlertDialog.Cancel asChild>
        <button
          type="button"
          className={cn(
            'px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors',
            stackedDeleteOptions && 'w-full',
          )}
        >
          Abbrechen
        </button>
      </AlertDialog.Cancel>
    );

    return (
      <div className="flex flex-col h-full">
        {/* List header / filters */}
        <div className="flex items-center gap-2 px-3 py-2 border-b border-border shrink-0 flex-wrap">
          {/* Member filter dropdown */}
          <select
            ref={memberSelectRef}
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
                : 'border-border text-muted-foreground hover:text-accent-foreground hover:bg-accent'
            }`}
          >
            {includePast ? 'Vergangene aus' : 'Vergangene ein'}
          </button>

          {/* Count badge */}
          {!retryEmptyList && (
            <span className="ml-auto text-xs text-muted-foreground">
              {blockers.length} {blockers.length === 1 ? 'Eintrag' : 'Einträge'}
            </span>
          )}
        </div>

        {/* Scrollable list */}
        <div ref={scrollContainerRef} className="flex-1 overflow-y-auto">
          {retryEmptyList ? (
            <div className="flex h-full px-4 text-center">
              <LoadError
                message="Sperrtermine konnten nicht geladen werden."
                onRetry={retryEmptyList}
              />
            </div>
          ) : groups.length === 0 ? (
            <div className="flex h-full px-4">
              <EmptyState
                title="Keine Sperrtermine gefunden."
                actionLabel="Filter zurücksetzen"
                onAction={resetFilters}
              />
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
                    memberName={memberNameById.get(blocker.member_id) ?? 'Unbekannt'}
                    memberColor={memberColorMap[blocker.member_id] ?? '#6B7280'}
                    onEdit={onEdit}
                    onDelete={handleDeleteRequest}
                    revealToken={revealed?.id === blocker.id ? revealed.token : undefined}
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
            <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[420px] rounded-lg border border-border bg-card p-6 shadow-xl">
              <AlertDialog.Title className="text-base font-semibold mb-2">
                Blocker löschen?
              </AlertDialog.Title>
              <AlertDialog.Description className="text-sm text-muted-foreground mb-6">
                {deleteTarget?.recurrence_group_id
                  ? seriesScopeDescription(seriesScope)
                  : `Der Blocker wird gelöscht. Du kannst das ${UNDO_MS / 1000} Sekunden lang rückgängig machen.`}
              </AlertDialog.Description>
              <div
                className={stackedDeleteOptions ? 'flex flex-col gap-2' : 'flex justify-end gap-2'}
              >
                {!stackedDeleteOptions && cancelButton}
                {deleteTarget?.recurrence_group_id ? (
                  <>
                    <button
                      type="button"
                      onClick={() => void handleDeleteConfirm(false, false)}
                      className={deleteOptionClass}
                    >
                      Nur diesen
                    </button>
                    {showThisMemberOption && (
                      <button
                        type="button"
                        onClick={() => void handleDeleteConfirm(true, false)}
                        className={deleteOptionClass}
                      >
                        Alle Wiederholungen (nur dieses Mitglied)
                      </button>
                    )}
                    {showAllMembersOption && (
                      <button
                        type="button"
                        onClick={() => void handleDeleteConfirm(true, true)}
                        className={deleteOptionClass}
                      >
                        Für alle Mitglieder löschen
                      </button>
                    )}
                  </>
                ) : (
                  <AlertDialog.Action asChild>
                    <button
                      type="button"
                      onClick={() => void handleDeleteConfirm(false, false)}
                      className={deleteOptionClass}
                    >
                      Löschen
                    </button>
                  </AlertDialog.Action>
                )}
                {stackedDeleteOptions && cancelButton}
              </div>
            </AlertDialog.Content>
          </AlertDialog.Portal>
        </AlertDialog.Root>
      </div>
    );
  }),
);

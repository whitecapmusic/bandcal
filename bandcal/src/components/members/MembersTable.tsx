import { useState, useRef, useEffect, type KeyboardEvent } from 'react';
import { ArrowUp, ArrowDown } from 'lucide-react';
import { MemberRow } from './MemberRow';
import { EmptyState } from '@/components/EmptyState';
import { type Member, type MemberFeed } from '@/lib/api';

type SortCol = 'name' | 'role' | 'instrument' | 'email';
type SortDir = 'asc' | 'desc';

interface MembersTableProps {
  members: Member[];
  feedsByMember: Record<number, MemberFeed[]>;
  sortCol: SortCol;
  sortDir: SortDir;
  onSort: (col: SortCol) => void;
  onEdit: (member: Member) => void;
  onToggleActive: (member: Member) => void;
  onDelete: (member: Member) => Promise<void> | void;
  /** Nach dem Löschen gibt es keine Nachbarzeile, die den Fokus nehmen könnte. */
  onNoRowLeft?: () => void;
  onRowClick: (member: Member) => void;
  onRoleFilter: (role: string) => void;
  /** Die Tabelle ist nur leer, wenn Suche oder Rolle alles ausblenden (D-21). */
  onResetFilters: () => void;
}

const COLUMNS: { key: SortCol; label: string }[] = [
  { key: 'name', label: 'Name' },
  { key: 'role', label: 'Rolle' },
  { key: 'instrument', label: 'Instrument' },
  { key: 'email', label: 'E-Mail' },
];

export function MembersTable({
  members,
  feedsByMember,
  sortCol,
  sortDir,
  onSort,
  onEdit,
  onToggleActive,
  onDelete,
  onNoRowLeft,
  onRowClick,
  onRoleFilter,
  onResetFilters,
}: MembersTableProps) {
  const [focusedRowIdx, setFocusedRowIdx] = useState(0);
  // Name-Knöpfe nach Mitglieds-ID, weil sich die Reihenfolge durch Filtern ändert.
  const nameRefs = useRef(new Map<number, HTMLButtonElement>());

  // Clamp focusedRowIdx wenn member-Liste schrumpft (z. B. nach Delete)
  useEffect(() => {
    if (focusedRowIdx >= members.length && members.length > 0) {
      setFocusedRowIdx(members.length - 1);
    }
  }, [members.length, focusedRowIdx]);

  // Der Fokus wandert nur hier, auf eine Navigationstaste hin. Ein Effekt würde
  // ihn beim Filtern aus dem Suchfeld ziehen. Enter und Leertaste macht der Knopf.
  function handleNameKeyDown(e: KeyboardEvent<HTMLButtonElement>, idx: number) {
    let target: number;
    if (e.key === 'ArrowDown') target = Math.min(idx + 1, members.length - 1);
    else if (e.key === 'ArrowUp') target = Math.max(idx - 1, 0);
    else if (e.key === 'Home') target = 0;
    else if (e.key === 'End') target = members.length - 1;
    else return;

    e.preventDefault();
    setFocusedRowIdx(target);
    nameRefs.current.get(members[target].id)?.focus();
  }

  // Nach dem Löschen verschwindet der fokussierte Knopf samt Zeile (D-22).
  async function handleDelete(member: Member) {
    // Nachbarn vorher merken, danach ist die Reihenfolge eine andere.
    const idx = members.findIndex((m) => m.id === member.id);
    const neighbourId = (members[idx + 1] ?? members[idx - 1])?.id;

    await onDelete(member);

    // Zwei Frames: Ein einzelner kann noch vor dem React-Commit laufen, dann
    // steht der alte Knopf noch und die Prüfung greift nicht.
    requestAnimationFrame(() => {
      requestAnimationFrame(() => {
        if (document.activeElement !== document.body) return;
        const next = neighbourId === undefined ? undefined : nameRefs.current.get(neighbourId);
        if (next) next.focus();
        else onNoRowLeft?.();
      });
    });
  }

  return (
    <div className="flex-1 overflow-auto rounded-md border border-border">
      <table className="w-full text-sm">
        <thead className="sticky top-0 bg-card z-10 border-b border-border">
          <tr>
            {COLUMNS.map((col) => (
              <th
                key={col.key}
                role="columnheader"
                aria-sort={
                  sortCol === col.key ? (sortDir === 'asc' ? 'ascending' : 'descending') : 'none'
                }
                tabIndex={0}
                className="px-4 py-3 text-left font-medium text-muted-foreground cursor-pointer hover:text-foreground transition-colors select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-inset"
                onClick={() => onSort(col.key)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    onSort(col.key);
                  }
                }}
              >
                <div className="flex items-center gap-1">
                  {col.label}
                  {sortCol === col.key &&
                    (sortDir === 'asc' ? (
                      <ArrowUp size={13} className="text-primary" />
                    ) : (
                      <ArrowDown size={13} className="text-primary" />
                    ))}
                </div>
              </th>
            ))}
            {/* Actions column — not sortable */}
            <th className="px-4 py-3 text-right font-medium text-muted-foreground w-24">
              Aktionen
            </th>
          </tr>
        </thead>
        <tbody>
          {members.length === 0 ? (
            <tr>
              <td colSpan={5} className="px-4">
                <EmptyState
                  title="Keine Mitglieder für diese Filter"
                  actionLabel="Filter zurücksetzen"
                  onAction={onResetFilters}
                />
              </td>
            </tr>
          ) : (
            members.map((member, idx) => (
              <MemberRow
                key={member.id}
                ref={(el) => {
                  if (el) nameRefs.current.set(member.id, el);
                  else nameRefs.current.delete(member.id);
                }}
                tabIndex={focusedRowIdx === idx ? 0 : -1}
                onKeyDown={(e) => handleNameKeyDown(e, idx)}
                onFocus={() => setFocusedRowIdx(idx)}
                member={member}
                feeds={feedsByMember[member.id] ?? []}
                onEdit={() => onEdit(member)}
                onToggleActive={() => onToggleActive(member)}
                onDelete={() => void handleDelete(member)}
                onRowClick={() => onRowClick(member)}
                onRoleClick={onRoleFilter}
              />
            ))
          )}
        </tbody>
      </table>
    </div>
  );
}

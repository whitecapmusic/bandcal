import { useState, useRef, useEffect, type KeyboardEvent } from 'react';
import { ArrowUp, ArrowDown } from 'lucide-react';
import { MemberRow } from './MemberRow';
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
  onDelete: (member: Member) => void;
  onRowClick: (member: Member) => void;
  onRoleFilter: (role: string) => void;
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
  onRowClick,
  onRoleFilter,
}: MembersTableProps) {
  const [focusedRowIdx, setFocusedRowIdx] = useState(0);
  const rowRefs = useRef<(HTMLTableRowElement | null)[]>([]);

  // Sync DOM focus to focused row index (skip when target already has focus)
  useEffect(() => {
    const target = rowRefs.current[focusedRowIdx];
    if (target && document.activeElement !== target) {
      target.focus();
    }
  }, [focusedRowIdx]);

  // Clamp focusedRowIdx wenn member-Liste schrumpft (z. B. nach Delete)
  useEffect(() => {
    if (focusedRowIdx >= members.length && members.length > 0) {
      setFocusedRowIdx(members.length - 1);
    }
  }, [members.length, focusedRowIdx]);

  function handleRowKeyDown(e: KeyboardEvent<HTMLTableRowElement>, idx: number) {
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setFocusedRowIdx(Math.min(idx + 1, members.length - 1));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setFocusedRowIdx(Math.max(idx - 1, 0));
    } else if (e.key === 'Home') {
      e.preventDefault();
      setFocusedRowIdx(0);
    } else if (e.key === 'End') {
      e.preventDefault();
      setFocusedRowIdx(members.length - 1);
    } else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      onRowClick(members[idx]);
    }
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
                  sortCol === col.key
                    ? sortDir === 'asc'
                      ? 'ascending'
                      : 'descending'
                    : 'none'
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
              <td colSpan={5} className="px-4 py-12 text-center text-muted-foreground">
                <p>Keine Mitglieder gefunden</p>
                <p className="text-xs mt-1 opacity-70">
                  Klicke &ldquo;Mitglied hinzufügen&rdquo; um das erste Mitglied anzulegen.
                </p>
              </td>
            </tr>
          ) : (
            members.map((member, idx) => (
              <MemberRow
                key={member.id}
                ref={(el) => {
                  rowRefs.current[idx] = el;
                }}
                tabIndex={focusedRowIdx === idx ? 0 : -1}
                onKeyDown={(e) => handleRowKeyDown(e, idx)}
                onFocus={() => setFocusedRowIdx(idx)}
                member={member}
                feeds={feedsByMember[member.id] ?? []}
                onEdit={() => onEdit(member)}
                onToggleActive={() => onToggleActive(member)}
                onDelete={() => onDelete(member)}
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

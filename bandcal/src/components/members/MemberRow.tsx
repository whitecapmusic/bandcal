import { useState, useRef, forwardRef, type KeyboardEvent } from 'react';
import {
  Pencil,
  UserX,
  UserCheck,
  CircleCheck,
  TriangleAlert,
  CircleDashed,
  Trash2,
} from 'lucide-react';
import { AlertDialog } from 'radix-ui';
import { RoleBadge } from './RoleBadge';
import { type Member, type MemberFeed } from '@/lib/api';
import { cn } from '@/lib/utils';

interface MemberRowProps {
  member: Member;
  feeds: MemberFeed[];
  onEdit: () => void;
  onToggleActive: () => void;
  onDelete: () => void;
  onRowClick: () => void;
  onRoleClick: (role: string) => void;
  tabIndex: number;
  onKeyDown: (e: KeyboardEvent<HTMLButtonElement>) => void;
  onFocus: () => void;
}

function getFeedStatus(feeds: MemberFeed[]): 'none' | 'error' | 'active' {
  if (feeds.length === 0) return 'none';
  const activeFeeds = feeds.filter((f) => f.enabled === 1);
  if (activeFeeds.some((f) => f.last_error)) return 'error';
  if (activeFeeds.length > 0) return 'active';
  return 'none';
}

// Jeder Stand hat eine eigene Form und einen Text, die Farbe allein sagt nichts (D-07).
const FEED_STATUS = {
  active: { label: 'Feed aktiv', Icon: CircleCheck, color: 'text-green-400' },
  error: { label: 'Feed-Fehler', Icon: TriangleAlert, color: 'text-red-400' },
  none: { label: 'Kein Feed', Icon: CircleDashed, color: 'text-muted-foreground' },
} as const;

export const MemberRow = forwardRef<HTMLButtonElement, MemberRowProps>(function MemberRow(
  {
    member,
    feeds,
    onEdit,
    onToggleActive,
    onDelete,
    onRowClick,
    onRoleClick,
    tabIndex,
    onKeyDown,
    onFocus,
  },
  ref,
) {
  const isActive = member.active === 1;
  const { label: feedLabel, Icon: FeedIcon, color: feedColor } = FEED_STATUS[getFeedStatus(feeds)];
  const [confirmOpen, setConfirmOpen] = useState(false);
  const deleteButtonRef = useRef<HTMLButtonElement>(null);

  return (
    <>
      <tr
        onClick={onRowClick}
        className={cn(
          'border-b border-border cursor-pointer hover:bg-muted/50 transition-colors',
          !isActive && 'opacity-40',
        )}
      >
        {/* Name + feed status icon */}
        <td className="px-4 py-3">
          <div className="flex items-center gap-2">
            {/* Bewusst ohne onClick: Der Klick (auch aus Enter und Leertaste) steigt
                zur Zeile auf. Ein zweiter Aufruf würde das Panel gleich wieder schließen. */}
            <button
              ref={ref}
              type="button"
              tabIndex={tabIndex}
              aria-label={`${member.name} öffnen`}
              onKeyDown={onKeyDown}
              onFocus={onFocus}
              className="text-sm font-medium text-left rounded cursor-pointer outline-none focus-visible:ring-2 focus-visible:ring-primary"
            >
              {member.name}
            </button>
            {/* `relative` hält den absolut liegenden sr-only-Text in der Zelle. */}
            <span title={feedLabel} className="relative inline-flex shrink-0">
              <FeedIcon size={12} aria-hidden="true" className={feedColor} />
              <span className="sr-only">{feedLabel}</span>
            </span>
          </div>
        </td>

        {/* Role badge — its own click filters by role, the cell opens like the row */}
        <td className="px-4 py-3">
          <RoleBadge role={member.role} onClick={onRoleClick.bind(null, member.role)} />
        </td>

        {/* Instrument */}
        <td className="px-4 py-3 text-sm text-muted-foreground">
          {member.instrument ?? <span className="opacity-40">&mdash;</span>}
        </td>

        {/* E-Mail */}
        <td className="px-4 py-3 text-sm text-muted-foreground">{member.email}</td>

        {/* Actions */}
        <td className="px-4 py-3">
          <div className="flex items-center gap-1 justify-end">
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onEdit();
              }}
              aria-label={`${member.name} bearbeiten`}
              className="p-1.5 rounded-md hover:bg-accent hover:text-accent-foreground transition-colors text-muted-foreground"
              title="Bearbeiten"
            >
              <Pencil size={14} />
            </button>
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onToggleActive();
              }}
              aria-label={`${member.name} ${isActive ? 'deaktivieren' : 'reaktivieren'}`}
              className="p-1.5 rounded-md hover:bg-accent hover:text-accent-foreground transition-colors text-muted-foreground"
              title={isActive ? 'Deaktivieren' : 'Reaktivieren'}
            >
              {isActive ? <UserX size={14} /> : <UserCheck size={14} />}
            </button>
            <button
              ref={deleteButtonRef}
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                setConfirmOpen(true);
              }}
              aria-label={`${member.name} löschen`}
              className="ml-2 p-1.5 rounded-md hover:bg-destructive/10 hover:text-destructive transition-colors text-destructive"
              title="Löschen"
            >
              <Trash2 size={14} />
            </button>
          </div>
        </td>
      </tr>

      <AlertDialog.Root open={confirmOpen} onOpenChange={setConfirmOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
          <AlertDialog.Content
            // Ohne Trigger gibt Radix den Fokus an body ab (D-22).
            onCloseAutoFocus={(e) => {
              e.preventDefault();
              if (document.activeElement === document.body) deleteButtonRef.current?.focus();
            }}
            className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[400px] rounded-lg border border-border bg-card p-6 shadow-xl"
          >
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Mitglied löschen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              <strong>{member.name}</strong> wirklich löschen? Alle verknüpften Daten
              (Kalender-Feed, Event-Zuordnungen, Sperrtermine) werden ebenfalls gelöscht.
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
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={() => {
                    onDelete();
                    setConfirmOpen(false);
                  }}
                  className="px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm font-medium hover:bg-destructive/90 transition-colors"
                >
                  Löschen
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
});

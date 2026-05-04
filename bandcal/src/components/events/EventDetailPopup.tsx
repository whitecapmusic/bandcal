import { useEffect, useRef, useState } from 'react';
import { Popover } from 'radix-ui';
import { MapPin, X, Send } from 'lucide-react';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import {
  type BandEvent,
  type EventConflict,
  EVENT_TYPE_COLORS,
  STATUS_LABELS,
  STATUS_DESCRIPTIONS,
  getStatusColor,
} from '@/lib/api';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { useTheme } from '@/hooks/useTheme';
import { SendDialog } from './SendDialog';
import { CancelDialog } from './CancelDialog';
import { SendStatusBadge } from './SendStatusBadge';
import { ConflictBadge } from './ConflictBadge';

interface EventDetailPopupProps {
  event: BandEvent | null;
  anchorEl: HTMLElement | null;
  onClose: () => void;
  onEdit: (event: BandEvent) => void;
  onRefresh?: () => void;
  /** Increment to force SendStatusBadge to re-fetch after a send */
  refreshCounter?: number;
  /** Conflicts for the currently shown event */
  conflicts?: EventConflict[];
}

export function EventDetailPopup({
  event,
  anchorEl,
  onClose,
  onEdit,
  onRefresh,
  refreshCounter,
  conflicts = [],
}: EventDetailPopupProps) {
  const isOpen = event !== null;
  const anchorRef = useRef<HTMLSpanElement | null>(null);

  const [sendDialogOpen, setSendDialogOpen] = useState(false);
  const [cancelDialogOpen, setCancelDialogOpen] = useState(false);
  const { theme } = useTheme();
  const isDark = theme === 'dark';

  // Position the virtual anchor near the clicked element
  useEffect(() => {
    if (anchorEl && anchorRef.current) {
      const rect = anchorEl.getBoundingClientRect();
      anchorRef.current.style.position = 'fixed';
      anchorRef.current.style.top = `${rect.bottom}px`;
      anchorRef.current.style.left = `${rect.left}px`;
      anchorRef.current.style.width = `${rect.width}px`;
      anchorRef.current.style.height = '0px';
      anchorRef.current.style.pointerEvents = 'none';
    }
  }, [anchorEl]);

  // Close send/cancel dialogs when popup closes
  useEffect(() => {
    if (!isOpen) {
      setSendDialogOpen(false);
      setCancelDialogOpen(false);
    }
  }, [isOpen]);

  if (!event) return null;

  const typeColor = EVENT_TYPE_COLORS[event.event_type];
  // [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen bei korruptem ISO.
  let dateStr = 'Datum ungültig';
  let startTime = '--:--';
  let endTime = '--:--';
  try {
    const startDate = parseLocalISO(event.start_at);
    const endDate = parseLocalISO(event.end_at);
    dateStr = format(startDate, 'dd.MM.yyyy', { locale: de });
    startTime = format(startDate, 'HH:mm');
    endTime = format(endDate, 'HH:mm');
  } catch {
    /* korruptes ISO — Fallback-Werte bleiben */
  }

  const isCancelled = event.status === 'CANCELLED';
  const statusDescription = STATUS_DESCRIPTIONS[event.status];
  const statusColor = getStatusColor(event.status, isDark);

  function handleEdit() {
    onClose();
    onEdit(event!);
  }

  return (
    <>
      {/* Virtual anchor element — positioned where the event bar was clicked */}
      <span ref={anchorRef} aria-hidden="true" />

      <Popover.Root
        open={isOpen}
        onOpenChange={(open) => {
          if (!open) onClose();
        }}
      >
        <Popover.Anchor asChild>
          <span
            style={{
              position: 'fixed',
              top: anchorEl ? anchorEl.getBoundingClientRect().bottom : 0,
              left: anchorEl ? anchorEl.getBoundingClientRect().left : 0,
              width: anchorEl ? anchorEl.getBoundingClientRect().width : 0,
              height: 0,
              pointerEvents: 'none',
            }}
          />
        </Popover.Anchor>

        <Popover.Portal>
          <Popover.Content
            className="z-[90] max-w-xs w-72 rounded-lg border border-border bg-popover text-popover-foreground shadow-lg p-4"
            sideOffset={6}
            align="start"
            avoidCollisions
            onOpenAutoFocus={(e) => e.preventDefault()}
          >
            {/* Header: color dot + title + close */}
            <div className="flex items-start gap-2 mb-3">
              <span
                className="mt-0.5 flex-shrink-0 w-3 h-3 rounded-full"
                style={{ backgroundColor: typeColor }}
              />
              <span className="font-semibold text-sm flex-1 leading-tight">{event.title}</span>
              <button
                type="button"
                onClick={onClose}
                className="flex-shrink-0 p-0.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
                aria-label="Schliessen"
              >
                <X size={14} />
              </button>
            </div>

            {/* Date/time */}
            <div className="text-xs text-muted-foreground mb-2">
              {dateStr}, {startTime} – {endTime} Uhr
            </div>

            {/* Location */}
            {event.location && (
              <div className="flex items-center gap-1.5 text-xs text-muted-foreground mb-2">
                <MapPin size={12} className="flex-shrink-0" />
                <span>{event.location}</span>
              </div>
            )}

            {/* Status badge (read-only) with tooltip */}
            <div className="mb-2">
              <TooltipProvider delayDuration={400}>
                <Tooltip>
                  <TooltipTrigger asChild>
                    <span
                      className={`inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-medium cursor-default ${isCancelled && isDark ? 'text-black' : 'text-white'}`}
                      style={{ backgroundColor: statusColor }}
                    >
                      {STATUS_LABELS[event.status]}
                    </span>
                  </TooltipTrigger>
                  <TooltipContent side="bottom" className="text-xs">
                    {statusDescription}
                  </TooltipContent>
                </Tooltip>
              </TooltipProvider>
            </div>

            {/* Description */}
            {event.description && (
              <p className="text-xs text-muted-foreground mb-2">{event.description}</p>
            )}

            {/* Manager notes */}
            {event.manager_notes && (
              <div className="text-xs text-muted-foreground mb-2 border-l-2 border-amber-500/50 pl-2">
                <span className="font-medium text-amber-600 dark:text-amber-400">
                  Manager-Notiz:
                </span>{' '}
                {event.manager_notes}
              </div>
            )}

            {/* Send status badge */}
            <div className="mb-2">
              <SendStatusBadge
                eventId={event.id}
                updatedAt={event.updated_at}
                refreshCounter={refreshCounter}
              />
            </div>

            {/* Conflict section */}
            {conflicts.length > 0 && (
              <div
                className="mb-3 px-2.5 py-2 rounded-md text-xs space-y-1"
                style={{ backgroundColor: '#EAB30820', borderLeft: '2px solid #EAB308' }}
              >
                <div className="flex items-center gap-1.5">
                  <ConflictBadge
                    conflicts={conflicts.map((c) => ({
                      memberName: c.memberName,
                      blockerTitle: c.blockerTitle,
                    }))}
                  />
                </div>
                <div className="space-y-0.5 pl-0.5">
                  {conflicts.map((c) => (
                    <p key={`${c.memberId}-${c.blockerTitle}`} className="text-muted-foreground">
                      {c.memberName}
                      {c.blockerTitle ? ` (${c.blockerTitle})` : ''}
                    </p>
                  ))}
                </div>
              </div>
            )}

            {/* Action buttons */}
            <div className="flex gap-2">
              <button
                type="button"
                onClick={handleEdit}
                className="flex-1 px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
              >
                Bearbeiten
              </button>

              {!isCancelled && (
                <button
                  type="button"
                  onClick={() => setSendDialogOpen(true)}
                  className="inline-flex items-center gap-1 px-3 py-1.5 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                  title="Einladung senden"
                >
                  <Send size={13} />
                  Senden
                </button>
              )}

              {isCancelled && (
                <button
                  type="button"
                  onClick={() => setCancelDialogOpen(true)}
                  className="inline-flex items-center gap-1 px-3 py-1.5 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors"
                  title="Absage senden"
                >
                  <Send size={13} />
                  Absage
                </button>
              )}
            </div>
          </Popover.Content>
        </Popover.Portal>
      </Popover.Root>

      {/* Send invitation dialog */}
      <SendDialog
        open={sendDialogOpen}
        onOpenChange={setSendDialogOpen}
        event={event}
        onSent={() => {
          setSendDialogOpen(false);
          onRefresh?.();
        }}
      />

      {/* Cancel dialog */}
      <CancelDialog
        open={cancelDialogOpen}
        onOpenChange={setCancelDialogOpen}
        event={event}
        onCancelled={() => {
          setCancelDialogOpen(false);
          onRefresh?.();
          onClose();
        }}
      />
    </>
  );
}

import { useEffect, useRef, useState } from 'react';
import { Popover, AlertDialog } from 'radix-ui';
import { X, Rss, PenLine, Lock } from 'lucide-react';
import { format, isSameDay } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { api, type Blocker, type BlockerSeriesScope } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { seriesScopeDescription } from './seriesScopeDescription';
import { cn } from '@/lib/utils';

interface BlockerDetailPopupProps {
  blocker: Blocker | null;
  memberName: string;
  memberColor: string;
  anchorEl: HTMLElement | null;
  onClose: () => void;
  onEdit: (blocker: Blocker) => void;
  onDelete: (blocker: Blocker, deleteSeries: boolean, allMembers: boolean) => void;
  /** Nimmt den Fokus beim Öffnen in das Popup. Per Maus bleibt er, wo er ist. */
  openedByKeyboard?: boolean;
  /** Ziel für den Fokus, wenn er beim Schließen sonst verloren wäre. */
  returnFocusTo?: () => HTMLElement | null;
  /** Position unter mehreren Sperren desselben Tages, `index` ab 1. */
  siblingPosition?: { index: number; total: number };
  onShowNext?: () => void;
}

function formatDateRange(startIso: string, endIso: string): string {
  try {
    const start = parseLocalISO(startIso);
    const end = parseLocalISO(endIso);
    if (isSameDay(start, end)) {
      return format(start, 'dd.MM.yyyy', { locale: de });
    }
    return `${format(start, 'dd.MM.', { locale: de })} \u2013 ${format(end, 'dd.MM.yyyy', { locale: de })}`;
  } catch {
    return startIso;
  }
}

export function BlockerDetailPopup({
  blocker,
  memberName,
  memberColor,
  anchorEl,
  onClose,
  onEdit,
  onDelete,
  openedByKeyboard = false,
  returnFocusTo,
  siblingPosition,
  onShowNext,
}: BlockerDetailPopupProps) {
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  // D-03/C2: Umfangs-Vorschau fuer den Serien-Loesch-Dialog + Request-Guard
  // gegen veraltete Antworten bei schnellem Zielwechsel (Runde 4, Luecke 3).
  const [seriesScope, setSeriesScope] = useState<BlockerSeriesScope | null>(null);
  const scopeReqRef = useRef(0);

  // Keep a ref to the last non-null blocker so we can use it in delete callbacks
  // even after the parent has cleared the blocker prop
  const blockerRef = useRef<Blocker | null>(null);
  if (blocker) blockerRef.current = blocker;

  const isOpen = blocker !== null && anchorEl !== null;

  // Live anchor rect: re-read on scroll/resize while popup is open so the
  // popover does not drift away from its origin during list scrolling.
  const [anchorRect, setAnchorRect] = useState<{
    top: number;
    left: number;
    width: number;
  } | null>(null);

  useEffect(() => {
    if (!isOpen || !anchorEl) {
      setAnchorRect(null);
      return;
    }
    function update() {
      // Ausgehängt misst das Element null: lieber an der letzten Stelle bleiben.
      if (!anchorEl?.isConnected) return;
      const rect = anchorEl.getBoundingClientRect();
      setAnchorRect({ top: rect.bottom, left: rect.left, width: rect.width });
    }
    update();
    window.addEventListener('scroll', update, { passive: true, capture: true });
    window.addEventListener('resize', update);
    return () => {
      window.removeEventListener('scroll', update, { capture: true });
      window.removeEventListener('resize', update);
    };
    // `blocker`: Nach einem Neuladen kann derselbe Balken an anderer Stelle stehen.
  }, [isOpen, anchorEl, blocker]);

  // Use current blocker for display, fall back to ref for stale callbacks
  const displayBlocker = blocker ?? blockerRef.current;
  const isManual = displayBlocker?.source === 'manual';
  const dateRange = displayBlocker
    ? formatDateRange(displayBlocker.start_at, displayBlocker.end_at)
    : '';

  // D-22: gilt für Popover und Löschdialog, beide haben keinen `Trigger`.
  // Nur verlorenen Fokus zurückgeben: bei der Übergabe an Modal oder Löschdialog
  // liegt er schon woanders.
  function restoreFocus(e: Event) {
    e.preventDefault();
    if (document.activeElement !== document.body) return;
    returnFocusTo?.()?.focus();
  }

  function handleEdit() {
    if (!blockerRef.current) return;
    const b = blockerRef.current;
    onClose();
    onEdit(b);
  }

  async function handleDeleteRequest() {
    if (!blockerRef.current) return;
    const b = blockerRef.current;
    if (b.recurrence_group_id) {
      const myReq = ++scopeReqRef.current;
      setSeriesScope(null); // nie Counts eines vorherigen Ziels stehen lassen
      let scope: BlockerSeriesScope | null = null;
      try {
        scope = await api.getBlockerSeriesScope(b.id);
      } catch (err) {
        showApiError(err, 'Serienumfang konnte nicht ermittelt werden');
      }
      if (myReq !== scopeReqRef.current) return; // out-of-order-Antwort: veralteter Klick, komplett verwerfen
      // Inzwischen weitergeblättert: der Dialog würde sonst die andere Sperre löschen.
      if (blockerRef.current?.id !== b.id) return;
      setSeriesScope(scope);
      setDeleteConfirmOpen(true);
    } else {
      onClose();
      onDelete(b, false, false);
    }
  }

  function handleDeleteSingle() {
    if (!blockerRef.current) return;
    const b = blockerRef.current;
    setDeleteConfirmOpen(false);
    onClose();
    onDelete(b, false, false);
  }

  function handleDeleteAll() {
    if (!blockerRef.current) return;
    const b = blockerRef.current;
    setDeleteConfirmOpen(false);
    onClose();
    onDelete(b, true, false);
  }

  function handleDeleteAllMembers() {
    if (!blockerRef.current) return;
    const b = blockerRef.current;
    setDeleteConfirmOpen(false);
    onClose();
    onDelete(b, true, true);
  }

  // D-02: gleiche Logik wie BlockerList — ab zwei Lösch-Optionen untereinander, Abbrechen zuletzt.
  const showThisMemberOption = seriesScope === null || seriesScope.thisMemberCount > 1;
  const showAllMembersOption = seriesScope === null || seriesScope.memberCount > 1;
  const stackedDeleteOptions = showThisMemberOption || showAllMembersOption;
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
    <>
      {/* Always render Popover — never unmount. Control via open prop only. */}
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
              top: anchorRect?.top ?? -9999,
              left: anchorRect?.left ?? -9999,
              width: anchorRect?.width ?? 0,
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
            // Der Platzhalter ist 0 px hoch, sein Umzug fällt sonst niemandem auf.
            updatePositionStrategy="always"
            aria-label={displayBlocker ? `Sperre: ${displayBlocker.title}` : undefined}
            onOpenAutoFocus={(e) => {
              if (!openedByKeyboard) e.preventDefault();
            }}
            onCloseAutoFocus={restoreFocus}
          >
            {displayBlocker && (
              <>
                {/* Header: color dot + title + close */}
                <div className="flex items-start gap-2 mb-3">
                  <span
                    className="mt-0.5 flex-shrink-0 w-3 h-3 rounded-full"
                    style={{ backgroundColor: memberColor }}
                  />
                  <div className="flex-1 min-w-0">
                    <span className="font-semibold text-sm leading-tight block truncate">
                      {displayBlocker.title}
                    </span>
                    <span className="text-xs text-muted-foreground">{memberName}</span>
                  </div>
                  <button
                    type="button"
                    onClick={onClose}
                    className="flex-shrink-0 p-0.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
                    aria-label="Schließen"
                  >
                    <X size={14} />
                  </button>
                </div>

                {/* Außerhalb aller blockerabhängigen Teile: der Knopf bleibt beim
                    Blättern eingehängt und behält den Fokus. */}
                {siblingPosition && siblingPosition.total > 1 && (
                  <div className="flex items-center justify-between gap-2 mb-3">
                    <span role="status" className="text-xs text-muted-foreground">
                      {`Sperre ${siblingPosition.index} von ${siblingPosition.total}`}
                    </span>
                    <button
                      type="button"
                      onClick={onShowNext}
                      className="px-2 py-1 rounded-md border border-border text-xs hover:bg-muted transition-colors"
                    >
                      Nächste Sperre
                    </button>
                  </div>
                )}

                {/* Date range */}
                <div className="text-xs text-muted-foreground mb-2">
                  {dateRange}
                  {displayBlocker.all_day === 1 && (
                    <span className="ml-2 px-1.5 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px]">
                      ganztägig
                    </span>
                  )}
                </div>

                {/* Source badge */}
                <div className="flex items-center gap-1.5 text-xs text-muted-foreground mb-2">
                  {isManual ? <PenLine size={12} /> : <Rss size={12} />}
                  <span>{isManual ? 'Manuell erstellt' : 'Importiert aus Feed'}</span>
                </div>

                {/* Note */}
                {displayBlocker.note && (
                  <p className="text-xs text-muted-foreground mb-3 border-l-2 border-border pl-2">
                    {displayBlocker.note}
                  </p>
                )}

                {/* Manager notes */}
                {displayBlocker.manager_notes && (
                  <div className="text-xs text-muted-foreground mb-3 border-l-2 border-amber-500/50 pl-2">
                    <span className="font-medium text-amber-600 dark:text-amber-400">
                      Manager-Notiz:
                    </span>{' '}
                    {displayBlocker.manager_notes}
                  </div>
                )}

                {/* Feed read-only hint */}
                {!isManual && (
                  <div className="flex items-center gap-1.5 text-xs text-muted-foreground mb-3">
                    <Lock size={11} />
                    <span>
                      {displayBlocker.deletable === 1
                        ? 'Aus einem früheren Feed importiert — wird von keinem Sync mehr verwaltet, kann gelöscht werden'
                        : 'Nur über Feed-Sync aktualisierbar'}
                    </span>
                  </div>
                )}

                {/* Actions (deletable: manuell ODER Legacy-Feed ohne Herkunft, Runde 5) */}
                {displayBlocker.deletable === 1 && (
                  <div className="flex items-center gap-2">
                    {isManual && (
                      <button
                        type="button"
                        onClick={handleEdit}
                        className="flex-1 px-3 py-1.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
                      >
                        Bearbeiten
                      </button>
                    )}
                    <button
                      type="button"
                      onClick={handleDeleteRequest}
                      className="px-3 py-1.5 rounded-md border border-destructive/40 text-destructive text-sm hover:bg-destructive/10 transition-colors"
                    >
                      Löschen
                    </button>
                  </div>
                )}
              </>
            )}
          </Popover.Content>
        </Popover.Portal>
      </Popover.Root>

      {/* Delete confirmation for recurring blockers */}
      <AlertDialog.Root open={deleteConfirmOpen} onOpenChange={setDeleteConfirmOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[100] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[100] -translate-x-1/2 -translate-y-1/2 w-[420px] rounded-lg border border-border bg-card p-6 shadow-xl"
            onCloseAutoFocus={restoreFocus}
          >
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Blocker löschen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-6">
              {seriesScopeDescription(seriesScope)}
            </AlertDialog.Description>
            <div
              className={stackedDeleteOptions ? 'flex flex-col gap-2' : 'flex justify-end gap-2'}
            >
              {!stackedDeleteOptions && cancelButton}
              <AlertDialog.Action asChild>
                <button type="button" onClick={handleDeleteSingle} className={deleteOptionClass}>
                  Nur diesen
                </button>
              </AlertDialog.Action>
              {showThisMemberOption && (
                <AlertDialog.Action asChild>
                  <button type="button" onClick={handleDeleteAll} className={deleteOptionClass}>
                    Alle Wiederholungen (nur dieses Mitglied)
                  </button>
                </AlertDialog.Action>
              )}
              {showAllMembersOption && (
                <AlertDialog.Action asChild>
                  <button
                    type="button"
                    onClick={handleDeleteAllMembers}
                    className={deleteOptionClass}
                  >
                    Für alle Mitglieder löschen
                  </button>
                </AlertDialog.Action>
              )}
              {stackedDeleteOptions && cancelButton}
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
}

import { useRef } from 'react';
import { Plus, List, Calendar, Cloud } from 'lucide-react';
import {
  STATUS_LABELS,
  STATUS_DESCRIPTIONS,
  getStatusColor,
  getStatusTextClass,
  EVENT_TYPE_COLORS,
  EVENT_TYPE_LABELS,
} from '@/lib/api';
import { ListSkeleton } from '@/components/ListSkeleton';
import { LoadError } from '@/components/LoadError';
import { EventList } from '@/components/events/EventList';
import { EventModal } from '@/components/events/EventModal';
import { CalendarView } from '@/components/events/CalendarView';
import { EventDetailPopup } from '@/components/events/EventDetailPopup';
import { CancelDialog } from '@/components/events/CancelDialog';
import { SendDialog } from '@/components/events/SendDialog';
import { ImportTab } from '@/components/icloud/ImportTab';
import { BatchForwardDialog } from '@/components/icloud/BatchForwardDialog';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { cn } from '@/lib/utils';
import { useEventsPage, ALL_STATUSES, ALL_TYPES } from '@/hooks/useEventsPage';
import { reloadThenRestoreFocus } from '@/hooks/useReloadAfterSync';

interface EventsProps {
  /** Pre-select a view mode (used by /calendar route) */
  defaultView?: 'list' | 'calendar';
}

export default function Events({ defaultView }: EventsProps) {
  const page = useEventsPage({ defaultView });

  // D-16: Beim Schließen ist der Termin schon aus dem Zustand, deshalb hier gemerkt. Ein neuer
  // Termin (Strg+N, Tageszelle, Weiterleiten) hat keine id.
  const openedIdRef = useRef<number | null>(null);
  const dialogEvent = page.sendDialogEvent ?? page.cancelDialogEvent;
  if (page.modalOpen) openedIdRef.current = page.editEvent?.id ?? null;
  else if (dialogEvent) openedIdRef.current = dialogEvent.id;

  /** Ersatzziel: Zeile oder Balken des Termins, sonst „Neuer Termin“. */
  function focusTargetFor(id: number | null): HTMLElement | null {
    const own =
      id === null
        ? null
        : document.querySelector<HTMLElement>(
            `[data-list-event-id="${id}"], [data-event-id="${id}"]`,
          );
    return own ?? page.newEventButtonRef.current;
  }

  const dialogFocusFallback = () => focusTargetFor(openedIdRef.current);

  /** Das Neuladen kann Zeile oder Balken nach der Fokus-Rückgabe noch aushängen. */
  function reloadAfterDialog(reload: () => Promise<unknown>) {
    const id = openedIdRef.current;
    void reloadThenRestoreFocus(reload, () => focusTargetFor(id));
  }

  function handleResetFilters() {
    page.resetFilters();
    // Der Knopf verschwindet mit dem gefilterten Zustand.
    page.newEventButtonRef.current?.focus();
  }

  return (
    <div className="flex flex-col h-full p-6 gap-4">
      {/* Page header */}
      <div className="flex items-center justify-between">
        <h1 className="text-2xl font-bold">Termine</h1>
        <div className="flex items-center gap-2">
          {/* View toggle */}
          <div className="flex items-center gap-1 bg-muted rounded-lg p-1">
            <button
              type="button"
              onClick={() => page.setView('list')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-medium transition-colors',
                page.view === 'list'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <List size={14} />
              Liste
            </button>
            <button
              type="button"
              onClick={() => page.setView('calendar')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-medium transition-colors',
                page.view === 'calendar'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Calendar size={14} />
              Kalender
            </button>
            <button
              type="button"
              onClick={() => page.setView('icloud')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-medium transition-colors',
                page.view === 'icloud'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Cloud size={14} />
              iCloud-Import
            </button>
          </div>

          <button
            ref={page.newEventButtonRef}
            type="button"
            onClick={page.handleNewEvent}
            className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
          >
            <Plus size={16} />
            Neuer Termin
          </button>
        </div>
      </div>

      {/* Shared filter bar -- hidden when iCloud-Import tab is active */}
      {page.view !== 'icloud' && (
        <div className="flex flex-wrap items-center gap-3">
          {/* Status filters */}
          <div className="flex items-center gap-1.5" role="group" aria-label="Status-Filter">
            <TooltipProvider delayDuration={400}>
              {ALL_STATUSES.map((status) => {
                const isActive = page.activeStatuses.has(status);
                const chipColor = getStatusColor(status, page.isDark);
                return (
                  <Tooltip key={status}>
                    <TooltipTrigger asChild>
                      <button
                        type="button"
                        onClick={() => page.toggleStatus(status)}
                        aria-pressed={isActive}
                        className={cn(
                          'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
                          isActive
                            ? 'border-transparent'
                            : 'border-border text-muted-foreground hover:border-muted-foreground',
                          isActive && getStatusTextClass(status, page.isDark),
                        )}
                        style={
                          isActive
                            ? {
                                backgroundColor: chipColor,
                                borderColor: chipColor,
                              }
                            : undefined
                        }
                      >
                        {STATUS_LABELS[status]}
                      </button>
                    </TooltipTrigger>
                    <TooltipContent side="bottom" className="text-xs">
                      {STATUS_DESCRIPTIONS[status]}
                    </TooltipContent>
                  </Tooltip>
                );
              })}
            </TooltipProvider>
          </div>

          <div className="w-px h-5 bg-border" />

          {/* Type filters */}
          <div className="flex items-center gap-1.5" role="group" aria-label="Typ-Filter">
            {ALL_TYPES.map((type) => {
              const isActive = page.activeTypes.has(type);
              return (
                <button
                  key={type}
                  type="button"
                  onClick={() => page.toggleType(type)}
                  aria-pressed={isActive}
                  className={cn(
                    'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
                    isActive
                      ? 'text-white border-transparent'
                      : 'border-border text-muted-foreground hover:border-muted-foreground',
                  )}
                  style={
                    isActive
                      ? {
                          backgroundColor: EVENT_TYPE_COLORS[type],
                          borderColor: EVENT_TYPE_COLORS[type],
                        }
                      : undefined
                  }
                >
                  {EVENT_TYPE_LABELS[type]}
                </button>
              );
            })}
          </div>

          <div className="flex-1" />

          {/* Past events toggle (only relevant for list view, but always visible) */}
          <button
            type="button"
            onClick={() => page.setShowPast((prev) => !prev)}
            aria-pressed={page.showPast}
            className={cn(
              'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
              page.showPast
                ? 'bg-primary text-primary-foreground border-primary'
                : 'border-border text-muted-foreground hover:border-muted-foreground',
            )}
          >
            Vergangene anzeigen
          </button>
        </div>
      )}

      {/* Main content area */}
      {page.loadFailed && page.view !== 'icloud' ? (
        <LoadError
          message="Termine konnten nicht geladen werden."
          onRetry={() => void page.handleRetryLoad()}
        />
      ) : !page.hasLoaded && page.view !== 'icloud' ? (
        <ListSkeleton label="Termine werden geladen" />
      ) : page.view === 'list' ? (
        <EventList
          events={page.filteredEvents}
          hasEvents={page.hasEvents}
          onCreate={page.handleNewEvent}
          onResetFilters={handleResetFilters}
          onEdit={page.handleEdit}
          onStatusChange={page.handleStatusChange}
          refreshCounter={page.refreshCounter}
          conflictMap={page.conflictMap}
          sendStatusMap={page.sendStatusMap}
        />
      ) : page.view === 'calendar' ? (
        <CalendarView
          events={page.filteredEvents}
          onDayClick={page.handleCalendarDayClick}
          onEventClick={page.handleCalendarEventClick}
          conflictMap={page.conflictMap}
          blockers={page.blockers}
          members={page.members}
        />
      ) : (
        <ImportTab
          onForwardSingle={page.handleForwardSingle}
          onForwardBatch={page.handleForwardBatch}
          onRefresh={page.handleImportTabRefresh}
          getFocusFallback={() => page.newEventButtonRef.current}
        />
      )}

      {/* Detail popup (calendar view) */}
      <EventDetailPopup
        event={page.popupEvent}
        anchorEl={page.popupAnchor}
        onClose={page.handlePopupClose}
        onEdit={page.handlePopupEdit}
        onRequestSend={page.handleRequestSend}
        onRequestCancel={page.handleRequestCancel}
        refreshCounter={page.refreshCounter}
        conflicts={page.popupEvent ? (page.conflictMap.get(page.popupEvent.id) ?? []) : []}
      />

      {/* Create/Edit modal */}
      <EventModal
        open={page.modalOpen}
        onOpenChange={page.handleModalOpenChange}
        event={page.editEvent}
        eventMemberIds={page.editEvent ? page.memberMap[page.editEvent.id] : undefined}
        returnFocusFallback={dialogFocusFallback}
        reportIfGone={page.reportIfGone}
        onStale={page.handleStaleResend}
        onSaved={() => {
          reloadAfterDialog(page.handleSaved);
          // Refresh ImportTab to update forwarded status
          page.importTabRefreshRef.current?.();
        }}
        initialDate={page.modalInitialDate}
        prefill={page.modalPrefill}
      />

      {/* Send dialog -- lifted from EventDetailPopup to avoid lifecycle race
          with Radix Popover onFocusOutside (FEM02 / 260527-ve3) */}
      {page.sendDialogEvent && (
        <SendDialog
          open={page.sendDialogEvent !== null}
          onOpenChange={(open) => {
            if (!open) page.handleSendDialogClose();
          }}
          event={page.sendDialogEvent}
          onSent={() => reloadAfterDialog(page.loadEvents)}
          returnFocusFallback={dialogFocusFallback}
          onStale={page.handleStaleResend}
        />
      )}

      {/* Cancel dialog -- the one place that sets CANCELLED (badge) or sends the cancel mail (EVT-06) */}
      {page.cancelDialogEvent && (
        <CancelDialog
          open={page.cancelDialogEvent !== null}
          onOpenChange={(open) => {
            if (!open) page.setCancelDialogEvent(null);
          }}
          event={page.cancelDialogEvent}
          sendStatus={page.sendStatusMap.get(page.cancelDialogEvent.id)}
          eventMemberIds={page.memberMap[page.cancelDialogEvent.id]}
          reportIfGone={() => page.reportIfGone(page.cancelDialogEvent!.id)}
          onCancelled={() => {
            page.setCancelDialogEvent(null);
            reloadAfterDialog(page.loadEvents);
          }}
          returnFocusFallback={dialogFocusFallback}
        />
      )}

      {/* Batch forward dialog for iCloud events */}
      <BatchForwardDialog
        open={page.batchDialogOpen}
        onOpenChange={page.setBatchDialogOpen}
        events={page.batchEvents}
        onForwarded={() => {
          page.setBatchDialogOpen(false);
          page.setBatchEvents([]);
          void page.loadEvents();
          page.importTabRefreshRef.current?.();
        }}
      />
    </div>
  );
}

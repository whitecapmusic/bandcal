import { useState, useEffect, useCallback, useMemo, useRef } from 'react';
import { useSearchParams } from 'react-router';
import { Plus, List, Calendar, Cloud } from 'lucide-react';
import { isPast, parseISO } from 'date-fns';
import {
  api,
  type BandEvent,
  type ICloudEvent,
  type Blocker,
  type Member,
  type EventStatus,
  type EventType,
  type EventConflict,
  STATUS_LABELS,
  STATUS_DESCRIPTIONS,
  getStatusColor,
  EVENT_TYPE_COLORS,
  EVENT_TYPE_LABELS,
} from '@/lib/api';
import { EventList } from '@/components/events/EventList';
import { EventModal, type EventPrefill } from '@/components/events/EventModal';
import { CalendarView } from '@/components/events/CalendarView';
import { EventDetailPopup } from '@/components/events/EventDetailPopup';
import { CancelDialog } from '@/components/events/CancelDialog';
import { ImportTab } from '@/components/icloud/ImportTab';
import { BatchForwardDialog } from '@/components/icloud/BatchForwardDialog';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { useTheme } from '@/hooks/useTheme';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

const ALL_STATUSES: EventStatus[] = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'];
const ALL_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

type ViewMode = 'list' | 'calendar' | 'icloud';

interface EventsProps {
  /** Pre-select a view mode (used by /calendar route) */
  defaultView?: 'list' | 'calendar';
}

export default function Events({ defaultView }: EventsProps) {
  const [events, setEvents] = useState<BandEvent[]>([]);
  const [memberMap, setMemberMap] = useState<Record<number, number[]>>({});
  const [conflictMap, setConflictMap] = useState<Map<number, EventConflict[]>>(new Map());
  const [blockers, setBlockers] = useState<Blocker[]>([]);
  const [members, setMembers] = useState<Member[]>([]);
  const [editEvent, setEditEvent] = useState<BandEvent | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [modalInitialDate, setModalInitialDate] = useState<Date | undefined>(undefined);
  const [modalPrefill, setModalPrefill] = useState<EventPrefill | null>(null);

  // Batch forward dialog state
  const [batchDialogOpen, setBatchDialogOpen] = useState(false);
  const [batchEvents, setBatchEvents] = useState<ICloudEvent[]>([]);

  // Ref to ImportTab's refresh function
  const importTabRefreshRef = useRef<(() => void) | null>(null);
  const [view, setView] = useState<ViewMode>(defaultView ?? 'list');
  const [searchParams, setSearchParams] = useSearchParams();

  // Shared filter state (applied to both list and calendar views)
  const [activeStatuses, setActiveStatuses] = useState<Set<EventStatus>>(
    new Set(['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED']),
  );
  const [activeTypes, setActiveTypes] = useState<Set<EventType>>(new Set(ALL_TYPES));
  const [showPast, setShowPast] = useState(false);
  const { theme } = useTheme();
  const isDark = theme === 'dark';

  function toggleStatus(status: EventStatus) {
    setActiveStatuses((prev) => {
      const next = new Set(prev);
      if (next.has(status)) next.delete(status);
      else next.add(status);
      return next;
    });
  }

  function toggleType(type: EventType) {
    setActiveTypes((prev) => {
      const next = new Set(prev);
      if (next.has(type)) next.delete(type);
      else next.add(type);
      return next;
    });
  }

  // Apply shared status + type filters; past filter only applies to list view
  const filteredEvents = useMemo(() => {
    return events
      .filter((e) => activeStatuses.has(e.status))
      .filter((e) => activeTypes.has(e.event_type))
      .filter((e) => {
        // Calendar/iCloud always shows events for visible period; list hides past by default
        if (view === 'calendar' || view === 'icloud' || showPast) return true;
        return !isPast(parseISO(e.end_at));
      })
      .sort((a, b) => a.start_at.localeCompare(b.start_at));
  }, [events, activeStatuses, activeTypes, showPast, view]);
  // Counter incremented on every loadEvents() so SendStatusBadge re-fetches even
  // when event.updated_at hasn't changed (e.g. after sending invitation emails)
  const refreshCounterRef = useRef(0);
  const [refreshCounter, setRefreshCounter] = useState(0);

  // Detail popup state
  const [popupEvent, setPopupEvent] = useState<BandEvent | null>(null);
  const [popupAnchor, setPopupAnchor] = useState<HTMLElement | null>(null);

  // Cancel dialog state — shown automatically when status changes to CANCELLED
  const [cancelDialogEvent, setCancelDialogEvent] = useState<BandEvent | null>(null);

  const loadEvents = useCallback(async () => {
    try {
      const list = await api.listEvents();
      setEvents(list);

      // Load member IDs per event + blockers + members in parallel
      const map: Record<number, number[]> = {};
      const [, blkrs, mbrs] = await Promise.all([
        Promise.all(
          list.map(async (e) => {
            try {
              map[e.id] = await api.getEventMembers(e.id);
            } catch (err) {
              showApiError(err, `Teilnehmer fuer Termin ${e.id} konnten nicht geladen werden`);
              map[e.id] = [];
            }
          }),
        ),
        api.listBlockers(undefined, false).catch((err) => {
          showApiError(err, 'Sperrtermine konnten nicht geladen werden');
          return [] as Blocker[];
        }),
        api.listMembers().catch((err) => {
          showApiError(err, 'Mitglieder konnten nicht geladen werden');
          return [] as Member[];
        }),
      ]);
      setMemberMap(map);
      setBlockers(blkrs);
      setMembers(mbrs);

      // Batch-load conflicts for ALL events (including past and cancelled per design decision)
      if (list.length > 0) {
        try {
          const eventIds = list.map((e) => e.id);
          const allConflicts = await api.getConflictsForEvents(eventIds);
          // Build Map<eventId, EventConflict[]> for O(1) lookup by event
          const cMap = new Map<number, EventConflict[]>();
          for (const conflict of allConflicts) {
            const existing = cMap.get(conflict.eventId);
            if (existing) {
              existing.push(conflict);
            } else {
              cMap.set(conflict.eventId, [conflict]);
            }
          }
          setConflictMap(cMap);
        } catch (err) {
          showApiError(err, 'Konflikte konnten nicht geladen werden');
          setConflictMap(new Map());
        }
      } else {
        setConflictMap(new Map());
      }

      // Increment refreshCounter so SendStatusBadges re-fetch on every reload,
      // including after sending emails (where event.updated_at doesn't change).
      refreshCounterRef.current += 1;
      setRefreshCounter(refreshCounterRef.current);
    } catch (err) {
      showApiError(err, 'Termine konnten nicht geladen werden');
    }
  }, []);

  useEffect(() => {
    void loadEvents();
  }, [loadEvents]);

  // Handle Ctrl+N shortcut from AppShell: ?new=true opens new event modal
  useEffect(() => {
    if (searchParams.get('new') === 'true') {
      setEditEvent(null);
      setModalInitialDate(undefined);
      setModalPrefill(null);
      setModalOpen(true);
      setSearchParams({});
    }
  }, [searchParams, setSearchParams]);

  function handleNewEvent() {
    setEditEvent(null);
    setModalInitialDate(undefined);
    setModalPrefill(null);
    setModalOpen(true);
  }

  function handleEdit(event: BandEvent) {
    setEditEvent(event);
    setModalInitialDate(undefined);
    setModalPrefill(null);
    setModalOpen(true);
  }

  async function handleStatusChange(id: number, status: EventStatus) {
    try {
      await api.updateEventStatus(id, status);
      await loadEvents();

      // Prompt to send cancel emails immediately when an event is marked cancelled
      if (status === 'CANCELLED') {
        const updatedEvents = await api.listEvents();
        const cancelledEvent = updatedEvents.find((e) => e.id === id) ?? null;
        if (cancelledEvent) {
          setCancelDialogEvent(cancelledEvent);
        }
      }
    } catch (err) {
      showApiError(err, 'Status konnte nicht geaendert werden');
    }
  }

  async function handleSaved() {
    await loadEvents();
  }

  function handleModalOpenChange(open: boolean) {
    setModalOpen(open);
    if (!open) {
      setEditEvent(null);
      setModalInitialDate(undefined);
      setModalPrefill(null);
    }
  }

  // Calendar: clicking empty day opens create modal with date pre-filled
  function handleCalendarDayClick(date: Date) {
    setEditEvent(null);
    setModalPrefill(null);
    // Pre-fill date at 19:00
    const d = new Date(date);
    d.setHours(19, 0, 0, 0);
    setModalInitialDate(d);
    setModalOpen(true);
  }

  // Calendar: clicking event bar opens detail popup
  function handleCalendarEventClick(event: BandEvent, el: HTMLElement) {
    setPopupEvent(event);
    setPopupAnchor(el);
  }

  function handlePopupClose() {
    setPopupEvent(null);
    setPopupAnchor(null);
  }

  function handlePopupEdit(event: BandEvent) {
    setPopupEvent(null);
    setPopupAnchor(null);
    handleEdit(event);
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
              onClick={() => setView('list')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-medium transition-colors',
                view === 'list'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <List size={14} />
              Liste
            </button>
            <button
              type="button"
              onClick={() => setView('calendar')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-medium transition-colors',
                view === 'calendar'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Calendar size={14} />
              Kalender
            </button>
            <button
              type="button"
              onClick={() => setView('icloud')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-sm font-medium transition-colors',
                view === 'icloud'
                  ? 'bg-card text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <Cloud size={14} />
              iCloud-Import
            </button>
          </div>

          <button
            type="button"
            onClick={handleNewEvent}
            className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
          >
            <Plus size={16} />
            Neuer Termin
          </button>
        </div>
      </div>

      {/* Shared filter bar — hidden when iCloud-Import tab is active */}
      {view !== 'icloud' && (
        <div className="flex flex-wrap items-center gap-3">
          {/* Status filters */}
          <div className="flex items-center gap-1.5">
            <TooltipProvider delayDuration={400}>
              {ALL_STATUSES.map((status) => {
                const isActive = activeStatuses.has(status);
                const chipColor = getStatusColor(status, isDark);
                return (
                  <Tooltip key={status}>
                    <TooltipTrigger asChild>
                      <button
                        type="button"
                        onClick={() => toggleStatus(status)}
                        className={cn(
                          'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
                          isActive
                            ? 'border-transparent'
                            : 'border-border text-muted-foreground hover:border-muted-foreground',
                          isActive &&
                            (status === 'CANCELLED' && isDark ? 'text-black' : 'text-white'),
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
          <div className="flex items-center gap-1.5">
            {ALL_TYPES.map((type) => {
              const isActive = activeTypes.has(type);
              return (
                <button
                  key={type}
                  type="button"
                  onClick={() => toggleType(type)}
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
            onClick={() => setShowPast((prev) => !prev)}
            className={cn(
              'px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
              showPast
                ? 'bg-primary text-primary-foreground border-primary'
                : 'border-border text-muted-foreground hover:border-muted-foreground',
            )}
          >
            Vergangene anzeigen
          </button>
        </div>
      )}

      {/* Main content area */}
      {view === 'list' ? (
        <EventList
          events={filteredEvents}
          onEdit={handleEdit}
          onStatusChange={handleStatusChange}
          refreshCounter={refreshCounter}
          conflictMap={conflictMap}
        />
      ) : view === 'calendar' ? (
        <CalendarView
          events={filteredEvents}
          onDayClick={handleCalendarDayClick}
          onEventClick={handleCalendarEventClick}
          conflictMap={conflictMap}
          blockers={blockers}
          members={members}
        />
      ) : (
        <ImportTab
          onForwardSingle={(icloudEvent: ICloudEvent) => {
            // Open EventModal with pre-filled iCloud event data
            setEditEvent(null);
            setModalInitialDate(undefined);
            setModalPrefill({
              title: icloudEvent.title,
              startAt: icloudEvent.startAt,
              endAt: icloudEvent.endAt,
              location: icloudEvent.location ?? '',
              description: icloudEvent.description ?? '',
              icloudEventId: icloudEvent.id,
            });
            setModalOpen(true);
          }}
          onForwardBatch={(selectedEvents: ICloudEvent[]) => {
            setBatchEvents(selectedEvents);
            setBatchDialogOpen(true);
          }}
          onRefresh={(refreshFn) => {
            importTabRefreshRef.current = refreshFn;
          }}
        />
      )}

      {/* Detail popup (calendar view) */}
      <EventDetailPopup
        event={popupEvent}
        anchorEl={popupAnchor}
        onClose={handlePopupClose}
        onEdit={handlePopupEdit}
        onRefresh={loadEvents}
        refreshCounter={refreshCounter}
        conflicts={popupEvent ? (conflictMap.get(popupEvent.id) ?? []) : []}
      />

      {/* Create/Edit modal */}
      <EventModal
        open={modalOpen}
        onOpenChange={handleModalOpenChange}
        event={editEvent}
        eventMemberIds={editEvent ? (memberMap[editEvent.id] ?? []) : undefined}
        onSaved={() => {
          void handleSaved();
          // Refresh ImportTab to update forwarded status
          importTabRefreshRef.current?.();
        }}
        initialDate={modalInitialDate}
        prefill={modalPrefill}
      />

      {/* Cancel dialog — auto-shown after status change to CANCELLED */}
      {cancelDialogEvent && (
        <CancelDialog
          open={cancelDialogEvent !== null}
          onOpenChange={(open) => {
            if (!open) setCancelDialogEvent(null);
          }}
          event={cancelDialogEvent}
          onCancelled={() => {
            setCancelDialogEvent(null);
            void loadEvents();
          }}
        />
      )}

      {/* Batch forward dialog for iCloud events */}
      <BatchForwardDialog
        open={batchDialogOpen}
        onOpenChange={setBatchDialogOpen}
        events={batchEvents}
        onForwarded={() => {
          setBatchDialogOpen(false);
          setBatchEvents([]);
          void loadEvents();
          importTabRefreshRef.current?.();
        }}
      />
    </div>
  );
}

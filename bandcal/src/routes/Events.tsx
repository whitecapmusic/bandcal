import { useState, useEffect, useCallback, useRef } from 'react';
import { useSearchParams } from 'react-router';
import { Plus, List, Calendar } from 'lucide-react';
import { api, type BandEvent, type EventStatus, type EventConflict } from '@/lib/api';
import { EventList } from '@/components/events/EventList';
import { EventModal } from '@/components/events/EventModal';
import { CalendarView } from '@/components/events/CalendarView';
import { EventDetailPopup } from '@/components/events/EventDetailPopup';
import { CancelDialog } from '@/components/events/CancelDialog';
import { cn } from '@/lib/utils';

interface EventsProps {
  /** Pre-select a view mode (used by /calendar route) */
  defaultView?: 'list' | 'calendar';
}

export default function Events({ defaultView }: EventsProps) {
  const [events, setEvents] = useState<BandEvent[]>([]);
  const [memberMap, setMemberMap] = useState<Record<number, number[]>>({});
  const [conflictMap, setConflictMap] = useState<Map<number, EventConflict[]>>(new Map());
  const [editEvent, setEditEvent] = useState<BandEvent | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [modalInitialDate, setModalInitialDate] = useState<Date | undefined>(undefined);
  const [view, setView] = useState<'list' | 'calendar'>(defaultView ?? 'list');
  const [searchParams, setSearchParams] = useSearchParams();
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

      // Load member IDs per event in parallel
      const map: Record<number, number[]> = {};
      await Promise.all(
        list.map(async (e) => {
          try {
            map[e.id] = await api.getEventMembers(e.id);
          } catch (err) {
            console.error(`[BandCal] getEventMembers(${e.id}) failed:`, err);
            map[e.id] = [];
          }
        }),
      );
      setMemberMap(map);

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
          console.error('[BandCal] getConflictsForEvents failed:', err);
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
      console.error('[BandCal] loadEvents failed:', err);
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
      setModalOpen(true);
      setSearchParams({});
    }
  }, [searchParams, setSearchParams]);

  function handleNewEvent() {
    setEditEvent(null);
    setModalInitialDate(undefined);
    setModalOpen(true);
  }

  function handleEdit(event: BandEvent) {
    setEditEvent(event);
    setModalInitialDate(undefined);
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
      console.error('[BandCal] updateEventStatus failed:', err);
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
    }
  }

  // Calendar: clicking empty day opens create modal with date pre-filled
  function handleCalendarDayClick(date: Date) {
    setEditEvent(null);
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

      {/* Main content area */}
      {view === 'list' ? (
        <EventList
          events={events}
          onEdit={handleEdit}
          onStatusChange={handleStatusChange}
          refreshCounter={refreshCounter}
          conflictMap={conflictMap}
        />
      ) : (
        <CalendarView
          events={events}
          onDayClick={handleCalendarDayClick}
          onEventClick={handleCalendarEventClick}
          conflictMap={conflictMap}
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
        onSaved={handleSaved}
        initialDate={modalInitialDate}
      />

      {/* Cancel dialog — auto-shown after status change to CANCELLED */}
      {cancelDialogEvent && (
        <CancelDialog
          open={cancelDialogEvent !== null}
          onOpenChange={(open) => { if (!open) setCancelDialogEvent(null); }}
          event={cancelDialogEvent}
          onCancelled={() => {
            setCancelDialogEvent(null);
            void loadEvents();
          }}
        />
      )}
    </div>
  );
}

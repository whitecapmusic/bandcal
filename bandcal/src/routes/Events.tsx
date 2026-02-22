import { useState, useEffect, useCallback } from 'react';
import { Plus, List, Calendar } from 'lucide-react';
import { api, type BandEvent, type EventStatus } from '@/lib/api';
import { EventList } from '@/components/events/EventList';
import { EventModal } from '@/components/events/EventModal';
import { cn } from '@/lib/utils';

export default function Events() {
  const [events, setEvents] = useState<BandEvent[]>([]);
  const [memberMap, setMemberMap] = useState<Record<number, number[]>>({});
  const [editEvent, setEditEvent] = useState<BandEvent | null>(null);
  const [modalOpen, setModalOpen] = useState(false);
  const [view, setView] = useState<'list' | 'calendar'>('list');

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
    } catch (err) {
      console.error('[BandCal] loadEvents failed:', err);
    }
  }, []);

  useEffect(() => {
    void loadEvents();
  }, [loadEvents]);

  function handleNewEvent() {
    setEditEvent(null);
    setModalOpen(true);
  }

  function handleEdit(event: BandEvent) {
    setEditEvent(event);
    setModalOpen(true);
  }

  async function handleStatusChange(id: number, status: EventStatus) {
    try {
      await api.updateEventStatus(id, status);
      await loadEvents();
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
    }
  }

  return (
    <div className="flex flex-col h-full p-6 gap-4">
      {/* Page header */}
      <div className="flex items-center justify-between">
        <h1 className="text-2xl font-bold">Termine</h1>
        <button
          type="button"
          onClick={handleNewEvent}
          className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
        >
          <Plus size={16} />
          Neuer Termin
        </button>
      </div>

      {/* View toggle */}
      <div className="flex items-center gap-1 bg-muted rounded-lg p-1 w-fit">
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
          title="Kommt in Plan 03"
        >
          <Calendar size={14} />
          Kalender
        </button>
      </div>

      {/* Main content area */}
      {view === 'list' ? (
        <EventList
          events={events}
          onEdit={handleEdit}
          onStatusChange={handleStatusChange}
        />
      ) : (
        <div className="flex items-center justify-center flex-1 text-muted-foreground text-sm">
          Kalenderansicht wird in einem spateren Update implementiert.
        </div>
      )}

      {/* Create/Edit modal */}
      <EventModal
        open={modalOpen}
        onOpenChange={handleModalOpenChange}
        event={editEvent}
        eventMemberIds={editEvent ? (memberMap[editEvent.id] ?? []) : undefined}
        onSaved={handleSaved}
      />
    </div>
  );
}

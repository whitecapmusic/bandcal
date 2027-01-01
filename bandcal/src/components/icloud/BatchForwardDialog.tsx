import { useState, useEffect, useCallback, useRef } from 'react';
import { Dialog } from 'radix-ui';
import { X, TriangleAlert, ChevronDown } from 'lucide-react';
import { format } from 'date-fns';
import { parseLocalISO } from '@/lib/dates';
import { de } from 'date-fns/locale';
import { toast } from 'sonner';
import {
  api,
  type ICloudEvent,
  type EventType,
  type ConflictInfo,
  EVENT_TYPE_LABELS,
  toIcloudSource,
} from '@/lib/api';
import { RecipientPicker } from '@/components/events/RecipientPicker';
import { useConflicts } from '@/hooks/useConflicts';
import { cn } from '@/lib/utils';
import { sendErrorText } from '@/lib/sendErrors';
import { keepOpenForToast } from '@/lib/toastOutside';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';

interface BatchForwardDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  events: ICloudEvent[];
  onForwarded: () => void;
}

interface EventRowState {
  eventType: EventType | null;
}

const EVENT_TYPES: EventType[] = ['Gig', 'Probe', 'Meeting', 'Sonstiges'];

function formatCompactTime(startAt: string, endAt: string): string {
  try {
    const start = parseLocalISO(startAt);
    const end = parseLocalISO(endAt);
    const dayStr = format(start, 'EEE d. MMM', { locale: de });
    const startTime = format(start, 'HH:mm');
    const endTime = format(end, 'HH:mm');
    return `${dayStr}, ${startTime}\u2013${endTime}`;
  } catch {
    return startAt;
  }
}

function EventConflictWarning({
  startAt,
  endAt,
  recipientIds,
}: {
  startAt: string;
  endAt: string;
  recipientIds: number[];
}) {
  const conflicts: ConflictInfo[] = useConflicts(startAt, endAt, recipientIds);
  if (conflicts.length === 0) return null;

  const names = [...new Set(conflicts.map((c) => c.memberName))];
  const label =
    names.length <= 3
      ? names.join(', ')
      : `${names.slice(0, 2).join(', ')} +${names.length - 2} weitere`;

  return (
    <span className="inline-flex items-center gap-1 text-xs text-amber-600 dark:text-amber-400">
      <TriangleAlert size={11} />
      {label} blockiert
    </span>
  );
}

export function BatchForwardDialog({
  open,
  onOpenChange,
  events,
  onForwarded,
}: BatchForwardDialogProps) {
  const [recipientIds, setRecipientIds] = useState<number[]>([]);
  const [sendImmediately, setSendImmediately] = useState(false);
  const [rowStates, setRowStates] = useState<Map<number, EventRowState>>(new Map());
  const [forwarding, setForwarding] = useState(false);
  const [progress, setProgress] = useState<{ current: number; total: number }>({
    current: 0,
    total: 0,
  });
  const [teilnehmerOpen, setTeilnehmerOpen] = useState(false);
  const [memberCount, setMemberCount] = useState(0);
  // Hat der Nutzer schon selbst gewählt, überschreibt die späte Antwort nichts mehr.
  const recipientsPickedRef = useRef(false);

  // Reset state when dialog opens
  useEffect(() => {
    if (open) {
      setSendImmediately(false);
      setForwarding(false);
      setProgress({ current: 0, total: 0 });
      setTeilnehmerOpen(false);
      // Clear recipients synchronously so stale member count from a previous
      // open does not flash in the UI while the async fetch is in flight.
      setRecipientIds([]);
      setMemberCount(0);
      recipientsPickedRef.current = false;
      // Initialize row states with null event type (user must select)
      const map = new Map<number, EventRowState>();
      for (const ev of events) {
        map.set(ev.id, { eventType: null });
      }
      setRowStates(map);

      // Fetch all active members and pre-select all
      api
        .listMembers()
        .then((list) => {
          const activeIds = list.filter((m) => m.active !== 0).map((m) => m.id);
          if (!recipientsPickedRef.current) setRecipientIds(activeIds);
          setMemberCount(activeIds.length);
        })
        .catch(() => {
          // Non-critical -- user can still manually select
          if (!recipientsPickedRef.current) setRecipientIds([]);
          setMemberCount(0);
        });
    }
  }, [open, events]);

  const setRowEventType = useCallback((eventId: number, eventType: EventType) => {
    setRowStates((prev) => {
      const next = new Map(prev);
      next.set(eventId, { eventType });
      return next;
    });
  }, []);

  // Check if all events have a type selected
  const allTypesSelected = events.every((ev) => {
    const row = rowStates.get(ev.id);
    return row?.eventType !== null && row?.eventType !== undefined;
  });

  async function handleForward() {
    if (!allTypesSelected) return;

    setForwarding(true);
    setProgress({ current: 0, total: events.length });

    let succeeded = 0;
    let failed = 0;
    let failedMails = 0;
    const errors: string[] = [];
    // D-28: nicht weitergeleitet, weil iCloud inzwischen etwas anderes zeigt.
    const changed: string[] = [];
    const gone: string[] = [];
    const skippedIds = new Set<number>();
    // Derselbe Grund (etwa ein nicht bestätigter Server) steht nur einmal in der Meldung.
    const sendFailures = new Map<string, string[]>();

    for (let i = 0; i < events.length; i++) {
      const ev = events[i];
      const row = rowStates.get(ev.id);
      if (!row?.eventType) continue;

      try {
        // [D-23] Anlegen und Verknuepfen in einer Transaktion (Status Option).
        const outcome = await api.createEventFromIcloud(
          ev.id,
          ev.title,
          ev.startAt,
          ev.endAt,
          ev.location ?? null,
          ev.description ?? null,
          null,
          ev.allDay === 1,
          row.eventType,
          recipientIds,
          toIcloudSource(ev),
        );

        switch (outcome.kind) {
          case 'sourceChanged':
            changed.push(`"${ev.title}"`);
            break;
          case 'sourceGone':
            gone.push(`"${ev.title}"`);
            break;
          case 'created':
            for (const id of outcome.skippedMemberIds) skippedIds.add(id);

            // Send invitation if checkbox is checked. A send failure does not undo
            // the (already committed) forward, so it is recorded as an error detail
            // without incrementing `failed`.
            if (sendImmediately) {
              try {
                // D-23: gescheiterte Empfänger stehen im Ergebnis, nicht in einer Ausnahme.
                const result = await api.sendEventInvitation(outcome.id);
                if (result.failed > 0) {
                  failedMails += result.failed;
                  // Ein Eintrag je Termin: das Backend stellt möglicherweise angekommene
                  // Mails nach vorn, so bleibt der Hinweis bei jedem Termin sichtbar.
                  errors.push(`Versand für "${ev.title}": ${sendErrorText(result.errors)}`);
                }
              } catch (err) {
                // M-7: surface the concrete reason instead of a generic message.
                const reason = typeof err === 'string' ? err : 'Fehler';
                sendFailures.set(reason, [...(sendFailures.get(reason) ?? []), `"${ev.title}"`]);
              }
            }

            succeeded++;
            break;
        }
      } catch (err) {
        failed++;
        errors.push(`"${ev.title}": ${typeof err === 'string' ? err : 'Fehler'}`);
      }

      setProgress({ current: i + 1, total: events.length });
    }

    setForwarding(false);
    if (changed.length > 0) {
      errors.push(`In iCloud geändert und deshalb nicht weitergeleitet: ${changed.join(', ')}`);
    }
    if (gone.length > 0) {
      errors.push(`In iCloud nicht mehr vorhanden: ${gone.join(', ')}`);
    }
    for (const [reason, titles] of sendFailures) {
      errors.push(`Versand für ${titles.join(', ')} fehlgeschlagen: ${reason}`);
    }
    if (skippedIds.size > 0) {
      const verb = skippedIds.size === 1 ? 'wurde' : 'wurden';
      errors.push(`${skippedIds.size} Teilnehmer gibt es nicht mehr und ${verb} nicht übernommen.`);
    }

    if (failed === 0 && failedMails === 0 && errors.length === 0) {
      toast.success(`${succeeded} Termine weitergeleitet`, { duration: 4000 });
    } else if (succeeded > 0) {
      // At least one event was forwarded, but some forwards or invitation sends
      // failed. Surface the concrete errors so none is silently lost
      // (M-7): a send-only failure leaves `failed === 0` but populates `errors`.
      // Termine und Mails werden getrennt gezählt.
      const mails =
        failedMails === 0
          ? ''
          : `, ${failedMails === 1 ? '1 E-Mail' : `${failedMails} E-Mails`} fehlgeschlagen`;
      const detail = errors.length > 0 ? ` — ${errors.join('; ')}` : '';
      toast.warning(`${succeeded} von ${events.length} Termine weitergeleitet${mails}${detail}`, {
        duration: Infinity,
      });
    } else {
      toast.error(`Weiterleitung fehlgeschlagen: ${errors.join('; ')}`, {
        duration: Infinity,
      });
    }

    // Auch ohne Erfolg: die Termine des Dialogs sind überholt, ein zweiter Versuch scheiterte
    // wieder. `onForwarded` schließt ihn und lädt die Importliste neu.
    if (succeeded > 0 || changed.length > 0 || gone.length > 0) {
      onForwarded();
    }
  }

  function handleClose() {
    if (forwarding) return;
    onOpenChange(false);
  }

  const progressPercent =
    progress.total > 0 ? Math.round((progress.current / progress.total) * 100) : 0;

  const allSelected = memberCount > 0 && recipientIds.length === memberCount;

  return (
    <Dialog.Root
      open={open}
      onOpenChange={(val) => {
        if (!val) handleClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-[70] bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
        <Dialog.Content
          aria-describedby={undefined}
          onInteractOutside={keepOpenForToast}
          className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[600px] max-w-[95vw] max-h-[85vh] flex flex-col rounded-lg border border-border bg-card shadow-xl data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0 data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95"
        >
          {/* Header */}
          <div className="flex items-center justify-between px-5 py-4 border-b border-border flex-shrink-0">
            <Dialog.Title className="text-base font-semibold">
              {events.length} Termine weiterleiten
            </Dialog.Title>
            <Dialog.Close asChild>
              <button
                type="button"
                onClick={handleClose}
                disabled={forwarding}
                className="p-1.5 rounded-md hover:bg-muted transition-colors text-muted-foreground disabled:opacity-50"
                aria-label="Schließen"
              >
                <X size={16} />
              </button>
            </Dialog.Close>
          </div>

          <Dialog.Description className="sr-only">
            Mehrere iCloud-Termine als BandCal-Termine weiterleiten
          </Dialog.Description>

          {/* Scrollable body */}
          <div className="flex-1 overflow-y-auto px-5 py-4 space-y-5">
            {/* Shared settings: recipients — collapsible */}
            <div className="border border-border rounded-md overflow-hidden">
              {/* Clickable header */}
              <button
                type="button"
                onClick={() => setTeilnehmerOpen((o) => !o)}
                disabled={forwarding}
                className="w-full flex items-center justify-between px-3 py-2 hover:bg-muted transition-colors text-left disabled:opacity-50"
              >
                <span className="text-sm font-medium">Teilnehmer</span>
                <div className="flex items-center gap-2">
                  {!teilnehmerOpen && (
                    <span className="text-xs text-muted-foreground">
                      {allSelected ? 'Alle' : `${recipientIds.length} ausgewählt`}
                    </span>
                  )}
                  <ChevronDown
                    size={15}
                    className={cn(
                      'text-muted-foreground transition-transform duration-200',
                      teilnehmerOpen ? 'rotate-180' : 'rotate-0',
                    )}
                  />
                </div>
              </button>

              {/* Expanded content */}
              {teilnehmerOpen && (
                <div className="px-3 pb-3 pt-2 border-t border-border">
                  <RecipientPicker
                    selectedIds={recipientIds}
                    onChange={(ids) => {
                      recipientsPickedRef.current = true;
                      setRecipientIds(ids);
                    }}
                  />
                </div>
              )}
            </div>

            {/* Status info (read-only) */}
            <div className="flex items-center gap-2 text-xs text-muted-foreground">
              <span>
                Status: <span className="font-medium text-foreground">Option</span> (für alle
                Termine)
              </span>
            </div>

            {/* Send immediately checkbox */}
            <label className="flex items-center gap-2 cursor-pointer">
              <input
                type="checkbox"
                checked={sendImmediately}
                onChange={(e) => setSendImmediately(e.target.checked)}
                disabled={forwarding}
                className="w-4 h-4 rounded border-border"
                style={{ accentColor: 'hsl(var(--primary))' }}
              />
              <span className="text-sm">E-Mails sofort senden</span>
            </label>

            {/* Event list */}
            <div className="space-y-1.5">
              <span className="text-sm font-medium">Termine</span>
              <div className="space-y-1">
                {events.map((ev) => {
                  const row = rowStates.get(ev.id);
                  const selectedType = row?.eventType ?? null;

                  return (
                    <div
                      key={ev.id}
                      className="flex items-center gap-3 px-3 py-2 rounded-md border border-border bg-muted/30"
                    >
                      {/* Date/time + title */}
                      <div className="flex-1 min-w-0">
                        <p className="text-sm font-medium truncate">{ev.title}</p>
                        <p className="text-xs text-muted-foreground">
                          {formatCompactTime(ev.startAt, ev.endAt)}
                          {ev.location && ` \u2014 ${ev.location}`}
                        </p>
                        {/* Conflict warning per row */}
                        <EventConflictWarning
                          startAt={ev.startAt}
                          endAt={ev.endAt}
                          recipientIds={recipientIds}
                        />
                      </div>

                      {/* Event type dropdown per row */}
                      <Select
                        value={selectedType ?? ''}
                        onValueChange={(val) => setRowEventType(ev.id, val as EventType)}
                        disabled={forwarding}
                      >
                        <SelectTrigger size="sm" className="w-[120px]">
                          <SelectValue placeholder="Typ..." />
                        </SelectTrigger>
                        <SelectContent>
                          {EVENT_TYPES.map((type) => (
                            <SelectItem key={type} value={type}>
                              {EVENT_TYPE_LABELS[type]}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    </div>
                  );
                })}
              </div>
            </div>

            {/* Progress bar */}
            {forwarding && (
              <div className="space-y-1.5">
                <div className="h-2 w-full rounded-full bg-muted overflow-hidden">
                  <div
                    className="h-full rounded-full bg-primary transition-all duration-300"
                    style={{ width: `${progressPercent}%` }}
                  />
                </div>
                <p className="text-xs text-muted-foreground">
                  {progress.current} von {progress.total} Termine weitergeleitet...
                </p>
              </div>
            )}
          </div>

          {/* Footer */}
          <div className="px-5 py-4 border-t border-border flex justify-end gap-2 flex-shrink-0">
            <Dialog.Close asChild>
              <button
                type="button"
                onClick={handleClose}
                disabled={forwarding}
                className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
              >
                Abbrechen
              </button>
            </Dialog.Close>
            <button
              type="button"
              onClick={() => void handleForward()}
              disabled={forwarding || !allTypesSelected}
              className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
            >
              {forwarding ? 'Weiterleiten...' : 'Weiterleiten'}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

import { useState, useEffect } from 'react';
import { AlertCircle, Check } from 'lucide-react';
import { api, type EventSendStatus } from '@/lib/api';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

interface SendStatusBadgeProps {
  eventId: number;
  /** Pass event.updated_at so the badge re-fetches when the event is saved */
  updatedAt?: string;
  /** Increment this counter to force a re-fetch (e.g. after sending emails) */
  refreshCounter?: number;
  /** Pre-fetched send status from batch loading (skips individual IPC call) */
  sendStatus?: EventSendStatus;
  className?: string;
}

export function SendStatusBadge({
  eventId,
  updatedAt,
  refreshCounter,
  sendStatus,
  className,
}: SendStatusBadgeProps) {
  const [fetchedStatus, setFetchedStatus] = useState<EventSendStatus | null>(null);

  useEffect(() => {
    if (sendStatus) return;
    api
      .getEventSendStatus(eventId)
      .then((s) => setFetchedStatus(s))
      .catch((err) => {
        showApiError(err, 'Sendestatus konnte nicht geladen werden');
      });
  }, [eventId, updatedAt, refreshCounter, sendStatus]);

  const resolvedStatus = sendStatus ?? fetchedStatus;

  if (!resolvedStatus) return null;

  // Kein last_sent_at: nie versendet -> kein Badge (Bestandsverhalten). Ausnahme: has_pending_update
  // ist seit G-09-1 auch für nie versendete Termine true, deshalb die Kopplung an has_sent_request.
  // Dann gab es einen gesendeten REQUEST an ein inzwischen ausgetragenes oder deaktiviertes
  // Mitglied und der Termin schuldet noch eine Mail (auch eine offene Absage bei abgesagten Terminen).
  if (
    !resolvedStatus.last_sent_at &&
    !(resolvedStatus.has_sent_request && resolvedStatus.has_pending_update)
  ) {
    return null;
  }

  const failedCount = resolvedStatus.recipients.filter((r) => r.status === 'failed').length;
  const failedSuffix = failedCount > 0 ? ` (${failedCount} fehlgeschlagen)` : '';

  // Determine badge type
  // Eine CANCEL-Zeile allein heißt nicht "Termin abgesagt": Ein ausgetragenes und wieder
  // eingetragenes Mitglied hat sie auch bei laufenden Terminen, wartet dann aber auf seine
  // Einladung (has_pending_member). Bei abgesagten Terminen ist das Feld immer false.
  if (resolvedStatus.method === 'CANCEL' && !resolvedStatus.has_pending_member) {
    return (
      <span
        className={cn(
          'inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium',
          'bg-red-100 text-red-800 dark:bg-red-900/30 dark:text-red-300',
          className,
        )}
      >
        Abgesagt{failedSuffix}
      </span>
    );
  }

  // D-20: Ohne has_sent_request hat niemand eine Einladung, auch wenn last_sent_at gesetzt ist
  // (nur gescheiterte Versuche, etwa am abgesagten Termin ohne offene Mail).
  if (!resolvedStatus.has_sent_request || resolvedStatus.has_pending_update) {
    return (
      <span
        className={cn(
          'inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium',
          'bg-amber-100 text-amber-800 dark:bg-amber-900/30 dark:text-amber-300',
          className,
        )}
      >
        <AlertCircle size={10} className="flex-shrink-0" />
        {/* D-24: jemand hat den aktuellen Stand -> teilweise, sonst gar nicht */}
        {resolvedStatus.has_current_recipient ? 'Teilweise gesendet' : 'Nicht gesendet'}
        {failedSuffix}
      </span>
    );
  }

  // Last method is REQUEST, the invitation reached someone and no pending update => sent
  return (
    <span
      className={cn(
        'inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium',
        'bg-green-100 text-green-800 dark:bg-green-900/30 dark:text-green-300',
        className,
      )}
    >
      <Check size={10} className="flex-shrink-0" />
      Gesendet{failedSuffix}
    </span>
  );
}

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
  className?: string;
}

export function SendStatusBadge({
  eventId,
  updatedAt,
  refreshCounter,
  className,
}: SendStatusBadgeProps) {
  const [sendStatus, setSendStatus] = useState<EventSendStatus | null>(null);

  useEffect(() => {
    api
      .getEventSendStatus(eventId)
      .then((status) => setSendStatus(status))
      .catch((err) => {
        showApiError(err, 'Sendestatus konnte nicht geladen werden');
      });
  }, [eventId, updatedAt, refreshCounter]);

  if (!sendStatus) return null;

  // No send log rows at all — never sent, show nothing
  if (!sendStatus.last_sent_at) return null;

  const failedCount = sendStatus.recipients.filter((r) => r.status === 'failed').length;
  const failedSuffix = failedCount > 0 ? ` (${failedCount} fehlgeschlagen)` : '';

  // Determine badge type
  if (sendStatus.method === 'CANCEL') {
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

  if (sendStatus.has_pending_update) {
    return (
      <span
        className={cn(
          'inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-medium',
          'bg-amber-100 text-amber-800 dark:bg-amber-900/30 dark:text-amber-300',
          className,
        )}
      >
        <AlertCircle size={10} className="flex-shrink-0" />
        Nicht gesendet{failedSuffix}
      </span>
    );
  }

  // Last method is REQUEST and no pending update => sent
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

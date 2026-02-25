import { toast } from 'sonner';
import { ErrorToast } from '@/components/ui/ErrorToast';
import { createElement } from 'react';

/**
 * Surface a backend API error as a German toast notification.
 * For simple errors: uses toast.error with 10s duration.
 * For errors with technical details (contains colon or parentheses): uses expandable ErrorToast.
 */
export function showApiError(err: unknown, context?: string): void {
  const raw = typeof err === 'string' ? err : String(err);
  const prefix = context ? `${context}: ` : '';
  const fullMessage = `${prefix}${raw}`;

  // Detect if error has technical detail structure (e.g. "SMTP: Connection refused" or "Database error: ...")
  const hasDetails = raw.includes(':') || raw.includes('(') || raw.length > 80;

  if (hasDetails && context) {
    // Show short context message with expandable technical details
    toast.custom(
      (id) => createElement(ErrorToast, { id, message: context, details: raw }),
      { duration: 10000 },
    );
  } else {
    toast.error(fullMessage, { duration: 10000 });
  }
}

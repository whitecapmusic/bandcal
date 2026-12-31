import { toast } from 'sonner';
import { ErrorToast } from '@/components/ui/ErrorToast';
import { createElement } from 'react';
import { errorText } from '@/lib/loadErrorId';

/**
 * Surface a backend API error as a German toast notification.
 * For simple errors: uses toast.error with 10s duration.
 * For errors with technical details (contains colon or parentheses): uses expandable ErrorToast.
 * `options.id` fasst Meldungen mit gleicher id zu einer zusammen.
 */
export function showApiError(err: unknown, context?: string, options?: { id?: string }): void {
  const raw = errorText(err);
  const prefix = context ? `${context}: ` : '';
  const fullMessage = `${prefix}${raw}`;

  // Detect if error has technical detail structure (e.g. "SMTP: Connection refused" or "Database error: ...")
  const hasDetails = raw.includes(':') || raw.includes('(') || raw.length > 80;

  const toastOptions = { duration: 10000, ...(options?.id ? { id: options.id } : {}) };

  if (hasDetails && context) {
    // Show short context message with expandable technical details
    toast.custom(
      (id) => createElement(ErrorToast, { id, message: context, details: raw }),
      toastOptions,
    );
  } else {
    toast.error(fullMessage, toastOptions);
  }
}

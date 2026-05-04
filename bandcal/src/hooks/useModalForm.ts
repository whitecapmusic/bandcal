import { useState } from 'react';
import { showApiError } from '@/lib/errors';

export interface UseModalFormOptions {
  /** The actual save logic (validation + API call). Throw to signal failure. */
  onSubmit: () => Promise<void>;
  /** Called after a successful save (e.g. onSaved() + onOpenChange(false)). */
  onSuccess: () => void;
  /** German context string for showApiError (e.g. "Termin speichern"). */
  errorContext: string;
}

export interface UseModalFormReturn {
  saving: boolean;
  saveError: string | null;
  setSaveError: (error: string | null) => void;
  handleSubmit: () => Promise<void>;
}

/**
 * Shared modal save-flow pattern.
 *
 * Encapsulates the saving/error state machine common to EventModal and
 * BlockerModal: set saving, clear error, try/catch with toast, finally reset.
 */
export function useModalForm({
  onSubmit,
  onSuccess,
  errorContext,
}: UseModalFormOptions): UseModalFormReturn {
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  async function handleSubmit(): Promise<void> {
    setSaving(true);
    setSaveError(null);
    try {
      await onSubmit();
      onSuccess();
    } catch (err) {
      // [FE-BUG-03 / D-07] err.message ohne "Error:"-Präfix für inline saveError-Anzeige.
      // showApiError unten extrahiert die Message bereits selbst.
      setSaveError(err instanceof Error ? err.message : String(err));
      showApiError(err, errorContext);
    } finally {
      setSaving(false);
    }
  }

  return { saving, saveError, setSaveError, handleSubmit };
}

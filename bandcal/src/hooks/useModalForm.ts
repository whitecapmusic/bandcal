import { useRef, useState } from 'react';
import { showApiError } from '@/lib/errors';

export interface UseModalFormOptions {
  /**
   * The actual save logic (validation + API call). Throw to signal failure,
   * resolve `false` to stop silently (no error, no onSuccess).
   */
  onSubmit: () => Promise<void | false>;
  /** Called after a successful save (e.g. onSaved() + onOpenChange(false)). */
  onSuccess: () => void;
  /** German context string for showApiError (e.g. "Termin speichern"). */
  errorContext: string;
}

export interface SubmitOptions {
  /** Ersetzt für diesen Aufruf das allgemeine `onSuccess`; `saving` bleibt bis zu seinem Ende. */
  onSuccess?: () => void | Promise<void>;
}

export interface UseModalFormReturn {
  saving: boolean;
  saveError: string | null;
  setSaveError: (error: string | null) => void;
  handleSubmit: () => Promise<void>;
  /** Wie `handleSubmit`; false bei Fehler, stillem Abbruch oder laufendem Speichern. */
  submitWith: (options?: SubmitOptions) => Promise<boolean>;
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

  // Ref statt `saving`: ein Doppelklick ruft zweimal auf, bevor neu gerendert ist.
  const submittingRef = useRef(false);

  async function submitWith(options?: SubmitOptions): Promise<boolean> {
    if (submittingRef.current) return false;
    submittingRef.current = true;
    setSaving(true);
    setSaveError(null);
    try {
      if ((await onSubmit()) === false) return false;
      const done: NonNullable<SubmitOptions['onSuccess']> = options?.onSuccess ?? onSuccess;
      await done();
      return true;
    } catch (err) {
      // [FE-BUG-03 / D-07] err.message ohne "Error:"-Präfix für inline saveError-Anzeige.
      // showApiError unten extrahiert die Message bereits selbst.
      setSaveError(err instanceof Error ? err.message : String(err));
      showApiError(err, errorContext);
      return false;
    } finally {
      submittingRef.current = false;
      setSaving(false);
    }
  }

  // Ohne Parameter: als `onClick` angehängt bekäme `submitWith` sonst das Ereignis.
  async function handleSubmit(): Promise<void> {
    await submitWith();
  }

  return { saving, saveError, setSaveError, handleSubmit, submitWith };
}

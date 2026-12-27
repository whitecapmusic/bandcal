import { useState, useRef, useEffect } from 'react';
import { toast } from 'sonner';
import { Check, Eye, EyeOff, TriangleAlert } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { api, type SettingKey, type PasswordState } from '@/lib/api';
import { useSettings } from '@/hooks/useSettings';
import { settingsPatchFor } from '@/lib/settingsPatch';

interface SettingsFieldProps {
  label: string;
  settingsKey: SettingKey;
  value: string;
  type?: 'text' | 'password' | 'number';
  placeholder?: string;
  description?: string;
  /** Called whenever the local input value changes (on every keystroke) */
  onValueChange?: (value: string) => void;
  /**
   * M-15: for password fields whose plaintext is no longer sent with the
   * settings payload. When `revealKey` is set and `state === 'set'`, the eye
   * toggle fetches the stored secret on demand via `api.revealPassword(revealKey)`
   * instead of just unmasking an empty field.
   */
  revealKey?: string;
  /**
   * D-10: tri-state of the stored secret (drives the "••••••••" placeholder
   * hint, the eye-toggle gate and the "nicht lesbar" warning). Default
   * `'unset'` — plain text fields that never use this prop are unaffected.
   */
  state?: PasswordState;
  /** Sperrt nur die Eingabe. Kein `disabled`: das kann den Blur-Save verschlucken. */
  readOnly?: boolean;
  /**
   * Eigene Speicherfunktion statt `updateSetting`; sie frischt den Context selbst auf.
   * Sie läuft bei jedem Verlassen und entscheidet selbst, ob sich etwas geändert hat:
   * `false` = nichts zu speichern, Ablehnung = Speichern gescheitert.
   */
  save?: (value: string) => Promise<boolean>;
  /** Ändert sich der Wert, verschwindet eine alte Fehlermeldung. */
  resetErrorKey?: number;
}

export function SettingsField({
  label,
  settingsKey,
  value,
  type = 'text',
  placeholder,
  description,
  onValueChange,
  revealKey,
  state = 'unset',
  readOnly = false,
  save,
  resetErrorKey,
}: SettingsFieldProps) {
  const [localValue, setLocalState] = useState(value);
  const localValueRef = useRef(value);
  const [showPassword, setShowPassword] = useState(false);
  const [revealed, setRevealed] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastSavedRef = useRef(value);
  // Nur echte Eingabe setzt den Merker; die Nummer zählt die übernommenen `value`-Stände.
  const dirtyRef = useRef(false);
  const loadCountRef = useRef(0);
  const fieldRef = useRef<HTMLDivElement>(null);
  const { applyLocalSettingsPatch } = useSettings();
  // Ob eine Elternkomponente den Stand mitführt, und ob sie die Eingabe selbst schützt.
  const controlled = onValueChange !== undefined;
  const parentGuards = save !== undefined;

  function setLocalValue(next: string) {
    localValueRef.current = next;
    setLocalState(next);
  }

  // Ein Speichern kann erst nach dem Reiterwechsel enden; dann gibt es das Feld nicht mehr.
  const mountedRef = useRef(true);

  // Clean up pending "Gespeichert"-Indicator timer on unmount so the timer
  // does not fire setState after the component is gone.
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (savedTimerRef.current !== null) {
        clearTimeout(savedTimerRef.current);
        savedTimerRef.current = null;
      }
    };
  }, []);

  // Sync with prop changes (e.g. when settings reload from DB or preset fills in value)
  // useEffect only fires when the `value` prop actually changes — not on every render.
  // While a secret is revealed (M-15), skip the reset so it isn't clobbered.
  // Use contains() instead of id-equality so the focus check also passes when
  // the eye-toggle (a sibling button) has focus — without this, an in-place
  // edit + tab to the eye would let an upstream reload clobber the input.
  useEffect(() => {
    if (revealed) return;
    loadCountRef.current += 1;
    // Mit `save` immer folgen, sonst zeigte das Feld etwas anderes, als gesendet wird.
    if (!parentGuards) {
      const focusInsideField = !!fieldRef.current?.contains(document.activeElement);
      const unsaved = dirtyRef.current && localValueRef.current !== lastSavedRef.current;
      if (controlled && focusInsideField && unsaved) return;
      if (!controlled && unsaved) {
        // Die Eingabe bleibt stehen; das nächste Verlassen speichert sie.
        lastSavedRef.current = value;
        return;
      }
    }
    dirtyRef.current = false;
    localValueRef.current = value;
    setLocalState(value);
    lastSavedRef.current = value;
  }, [value, revealed, controlled, parentGuards]);

  useEffect(() => {
    setError(null);
  }, [resetErrorKey]);

  function handleChange(e: React.ChangeEvent<HTMLInputElement>) {
    const newVal = e.target.value;
    dirtyRef.current = true;
    setLocalValue(newVal);
    onValueChange?.(newVal);
  }

  async function handleBlur() {
    // Mit `save` kennt nur die Elternkomponente den gespeicherten Stand: ein Feld kann
    // mitgespeichert worden sein, ohne dass sich seine `value`-Prop geändert hat.
    if (!save && (!dirtyRef.current || localValue === lastSavedRef.current)) return; // no change
    setError(null);
    const loads = loadCountRef.current;

    try {
      if (save) {
        if (!(await save(localValue))) return;
      } else {
        await api.updateSetting(settingsKey, localValue);
        // Globalen SettingsContext spiegeln (nur im Erfolgsfall), z. B. für den CancelDialog.
        applyLocalSettingsPatch(settingsPatchFor(settingsKey, localValue));
        if (localValueRef.current === localValue) dirtyRef.current = false;
        // Einen inzwischen geladenen Wert nicht überschreiben.
        if (loadCountRef.current === loads) lastSavedRef.current = localValue;
      }
      if (!mountedRef.current) return;
      setSaved(true);
      if (savedTimerRef.current) clearTimeout(savedTimerRef.current);
      savedTimerRef.current = setTimeout(() => setSaved(false), 2000);
    } catch (err) {
      const reason = typeof err === 'string' ? err : 'Speichern fehlgeschlagen';
      if (mountedRef.current) {
        setError(reason);
        return;
      }
      // Am Feld sähe die Meldung niemand. Passwort und Adresse (mit Zugangsdaten möglich)
      // dürfen auch dann nicht hinein, wenn der Fehlertext die Eingabe wiederholt.
      const secret = type === 'password' || settingsKey === 'caldav_url';
      const safe = secret && localValue ? reason.split(localValue).join('…') : reason;
      toast.error(`${label} konnte nicht gespeichert werden: ${safe}`, { duration: 10000 });
    }
  }

  async function handleToggleShow() {
    // M-15/D-10: reveal the stored secret on demand the first time the eye is
    // opened on an untouched, already-set password field — the plaintext only
    // crosses IPC here, on explicit user action. Gated on state === 'set':
    // an 'unreadable' value cannot be decrypted on this machine and the
    // toggle is disabled below anyway (belt-and-suspenders). The gate is kept
    // in a separate boolean (rather than inlined into the `if`) so TypeScript
    // does not narrow `state` to the literal `'set'` for the rest of this
    // function — the catch below still needs to distinguish 'unreadable'.
    const canRevealNow = state === 'set';
    if (!showPassword && revealKey && canRevealNow && !revealed && localValue === '') {
      setError(null);
      try {
        const secret = await api.revealPassword(revealKey);
        setLocalValue(secret);
        setRevealed(true);
        // Revealing is not an edit — keep blur from re-saving the same value.
        // Deliberately NOT propagated via onValueChange: that would change the
        // `value` prop and fight the sync effect. Consumers that need the secret
        // for an action (e.g. a connection test) fetch it via revealPassword too.
        lastSavedRef.current = secret;
        dirtyRef.current = false;
      } catch (err) {
        // D-10: 'unreadable' has a specific, actionable cause -- name it
        // instead of the generic message so the user does not suspect the
        // wrong thing (e.g. a broken CalDAV connection). Cast back to the
        // declared union: `canRevealNow` narrows `state` to the literal
        // 'set' by this point (aliased-condition narrowing), but the reveal
        // call is async -- the underlying value can only be 'unreadable' if
        // decryption itself fails, which this branch must still be able to
        // report accurately.
        const currentState = state as PasswordState;
        setError(
          currentState === 'unreadable'
            ? 'Passwort kann auf diesem Rechner nicht entschlüsselt werden — es wurde von einem anderen Windows-Benutzer oder auf einem anderen Rechner hinterlegt.'
            : typeof err === 'string'
              ? err
              : 'Passwort konnte nicht angezeigt werden',
        );
        return;
      }
    }
    setShowPassword((v) => !v);
  }

  const inputType = type === 'password' ? (showPassword ? 'text' : 'password') : type;
  // D-10: three-way placeholder -- 'unreadable' wins over the "already set"
  // hint, since the stored value cannot be decrypted on this machine at all.
  const effectivePlaceholder =
    type === 'password' && state === 'unreadable'
      ? 'Nicht lesbar'
      : type === 'password' && state === 'set' && localValue === ''
        ? '••••••••'
        : placeholder;

  return (
    <div ref={fieldRef} className="space-y-1.5">
      <Label htmlFor={`field-${settingsKey}`} className="text-sm font-medium text-foreground">
        {label}
      </Label>
      <div className="relative flex items-center">
        <Input
          id={`field-${settingsKey}`}
          type={inputType}
          value={localValue}
          placeholder={effectivePlaceholder}
          readOnly={readOnly}
          onChange={handleChange}
          onBlur={handleBlur}
          aria-describedby={
            state === 'unreadable' ? `field-${settingsKey}-unreadable-hint` : undefined
          }
          className={[
            'pr-8',
            readOnly ? 'opacity-60 cursor-not-allowed' : '',
            type === 'password' ? 'pr-16' : '',
            'focus-visible:ring-[var(--color-mint)] focus-visible:ring-offset-0',
            error ? 'border-red-500' : '',
          ].join(' ')}
        />
        {/* Password eye toggle */}
        {type === 'password' && (
          <button
            type="button"
            tabIndex={-1}
            onClick={handleToggleShow}
            disabled={state === 'unreadable'}
            title={
              state === 'unreadable'
                ? 'Passwort kann auf diesem Rechner nicht entschlüsselt werden'
                : undefined
            }
            className="absolute right-8 text-muted-foreground hover:text-foreground transition-colors disabled:opacity-40 disabled:cursor-not-allowed disabled:hover:text-muted-foreground"
            aria-label={showPassword ? 'Passwort verbergen' : 'Passwort anzeigen'}
          >
            {showPassword ? <EyeOff size={16} /> : <Eye size={16} />}
          </button>
        )}
        {/* Saved checkmark */}
        {saved && (
          <span className="absolute right-2 text-green-400 animate-fade-out">
            <Check size={16} />
          </span>
        )}
      </div>
      {description && (
        <p className="text-xs text-muted-foreground leading-relaxed">{description}</p>
      )}
      {/* D-10: 'unreadable' is a warning (amber), not an error (red) -- the app
          keeps working, the stored value just can't be decrypted on this machine. */}
      {state === 'unreadable' && (
        <div
          id={`field-${settingsKey}-unreadable-hint`}
          className="flex gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2"
        >
          <TriangleAlert size={14} className="text-amber-600 dark:text-amber-400 shrink-0 mt-0.5" />
          <p className="text-xs text-amber-700 dark:text-amber-300">
            Gespeichertes Passwort nicht lesbar — es wurde von einem anderen Windows-Benutzer oder
            auf einem anderen Rechner hinterlegt. Neu eingeben, um es zu ersetzen.
          </p>
        </div>
      )}
      {error && <p className="text-xs text-red-400">{error}</p>}
    </div>
  );
}

import { useState, useRef, useEffect } from 'react';
import { Check, Eye, EyeOff } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { api, type SettingKey } from '@/lib/api';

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
   * settings payload. When `revealKey` is set and `isSet` is true, the eye
   * toggle fetches the stored secret on demand via `api.revealPassword(revealKey)`
   * instead of just unmasking an empty field.
   */
  revealKey?: string;
  /** Whether a secret is already stored (drives the "••••••••" placeholder hint). */
  isSet?: boolean;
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
  isSet = false,
}: SettingsFieldProps) {
  const [localValue, setLocalValue] = useState(value);
  const [showPassword, setShowPassword] = useState(false);
  const [revealed, setRevealed] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastSavedRef = useRef(value);
  const fieldRef = useRef<HTMLDivElement>(null);

  // Clean up pending "Gespeichert"-Indicator timer on unmount so the timer
  // does not fire setState after the component is gone.
  useEffect(() => {
    return () => {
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
    const focusInsideField = !!fieldRef.current?.contains(document.activeElement);
    if (!focusInsideField && !revealed) {
      setLocalValue(value);
      lastSavedRef.current = value;
    }
  }, [value, revealed]);

  function handleChange(e: React.ChangeEvent<HTMLInputElement>) {
    const newVal = e.target.value;
    setLocalValue(newVal);
    onValueChange?.(newVal);
  }

  async function handleBlur() {
    if (localValue === lastSavedRef.current) return; // no change
    setError(null);

    try {
      await api.updateSetting(settingsKey, localValue);
      lastSavedRef.current = localValue;
      setSaved(true);
      if (savedTimerRef.current) clearTimeout(savedTimerRef.current);
      savedTimerRef.current = setTimeout(() => setSaved(false), 2000);
    } catch (err) {
      setError(typeof err === 'string' ? err : 'Speichern fehlgeschlagen');
    }
  }

  async function handleToggleShow() {
    // M-15: reveal the stored secret on demand the first time the eye is opened
    // on an untouched, already-set password field — the plaintext only crosses
    // IPC here, on explicit user action.
    if (!showPassword && revealKey && isSet && !revealed && localValue === '') {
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
      } catch (err) {
        setError(typeof err === 'string' ? err : 'Passwort konnte nicht angezeigt werden');
        return;
      }
    }
    setShowPassword((v) => !v);
  }

  const inputType = type === 'password' ? (showPassword ? 'text' : 'password') : type;
  // Hint that a secret is stored even though its plaintext is not loaded (M-15).
  const effectivePlaceholder =
    type === 'password' && isSet && localValue === '' ? '••••••••' : placeholder;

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
          onChange={handleChange}
          onBlur={handleBlur}
          className={[
            'pr-8',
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
            className="absolute right-8 text-muted-foreground hover:text-foreground transition-colors"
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
      {error && <p className="text-xs text-red-400">{error}</p>}
    </div>
  );
}

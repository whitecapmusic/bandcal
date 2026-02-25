import { useState, useRef, useEffect } from 'react';
import { Check, Eye, EyeOff } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { api } from '@/lib/api';

interface SettingsFieldProps {
  label: string;
  settingsKey: string;
  value: string;
  type?: 'text' | 'password' | 'number';
  placeholder?: string;
  description?: string;
  /** Called whenever the local input value changes (on every keystroke) */
  onValueChange?: (value: string) => void;
}

export function SettingsField({
  label,
  settingsKey,
  value,
  type = 'text',
  placeholder,
  description,
  onValueChange,
}: SettingsFieldProps) {
  const [localValue, setLocalValue] = useState(value);
  const [showPassword, setShowPassword] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const savedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const lastSavedRef = useRef(value);

  // Sync with prop changes (e.g. when settings reload from DB or preset fills in value)
  // useEffect only fires when the `value` prop actually changes — not on every render
  useEffect(() => {
    if (document.activeElement?.id !== `field-${settingsKey}`) {
      setLocalValue(value);
      lastSavedRef.current = value;
    }
  }, [value, settingsKey]);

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

  const inputType = type === 'password' ? (showPassword ? 'text' : 'password') : type;

  return (
    <div className="space-y-1.5">
      <Label
        htmlFor={`field-${settingsKey}`}
        className="text-sm font-medium text-foreground"
      >
        {label}
      </Label>
      <div className="relative flex items-center">
        <Input
          id={`field-${settingsKey}`}
          type={inputType}
          value={localValue}
          placeholder={placeholder}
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
            onClick={() => setShowPassword((v) => !v)}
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
      {error && (
        <p className="text-xs text-red-400">{error}</p>
      )}
    </div>
  );
}

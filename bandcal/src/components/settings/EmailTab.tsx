import { useState, useEffect, useRef } from 'react';
import { Check, Info, Loader2 } from 'lucide-react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { Settings, api } from '@/lib/api';
import { parseLocalISO } from '@/lib/dates';
import { useSettings } from '@/hooks/useSettings';
import { settingsPatchFor } from '@/lib/settingsPatch';
import { SettingsField } from './SettingsField';
import { smtpPresets } from './SmtpPresets';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Button } from '@/components/ui/button';
import { showApiError } from '@/lib/errors';

interface EmailTabProps {
  settings: Settings;
  refresh: () => void;
}

type TestStatus =
  | { phase: 'idle' }
  | { phase: 'connecting' }
  | { phase: 'sending' }
  | { phase: 'success'; message: string }
  | { phase: 'error'; message: string };

export function EmailTab({ settings, refresh }: EmailTabProps) {
  // AUD-017: patch the global SettingsContext directly after a successful save so
  // Header.tsx's autoSendEnabled-Memo reflects the new state without an app restart.
  const { applyLocalSettingsPatch } = useSettings();

  // Local mirror of SMTP fields — updated by preset selection and onValueChange callbacks
  const [smtpHost, setSmtpHost] = useState(settings.smtp_host);
  const [smtpPort, setSmtpPort] = useState(String(settings.smtp_port));
  const [smtpEncryption, setSmtpEncryption] = useState(settings.smtp_encryption);
  // Track user/password to determine if test button should be enabled.
  // M-15: the plaintext password is no longer sent with settings; start empty
  // and rely on settings.smtp_password_state to know a secret is already stored.
  const [smtpUserLocal, setSmtpUserLocal] = useState(settings.smtp_user);
  const [smtpPasswordLocal, setSmtpPasswordLocal] = useState('');

  const [selectedPreset, setSelectedPreset] = useState('Benutzerdefiniert');
  const [recipientEmail, setRecipientEmail] = useState(settings.organizer_email);
  const [testStatus, setTestStatus] = useState<TestStatus>({ phase: 'idle' });

  // Track mount + active timer so the SMTP test phase transition does not
  // setState on an unmounted component.
  const isMountedRef = useRef(true);
  const sendingTimerRef = useRef<number | null>(null);
  useEffect(() => {
    isMountedRef.current = true;
    return () => {
      isMountedRef.current = false;
      if (sendingTimerRef.current !== null) {
        window.clearTimeout(sendingTimerRef.current);
        sendingTimerRef.current = null;
      }
    };
  }, []);

  // Update recipient if organizer email changes (and field is empty)
  useEffect(() => {
    if (settings.organizer_email && recipientEmail === '') {
      setRecipientEmail(settings.organizer_email);
    }
  }, [settings.organizer_email, recipientEmail]);

  // Is the test button enabled?
  const canTest =
    smtpHost.trim() !== '' &&
    smtpPort.trim() !== '' &&
    smtpUserLocal.trim() !== '' &&
    // M-15: a stored password (smtp_password_state === 'set') counts —
    // send_test_email reads the secret from the DB, so the user need not
    // re-type it just to test. D-10: 'unreadable' does NOT count.
    (settings.smtp_password_state === 'set' || smtpPasswordLocal.trim() !== '') &&
    recipientEmail.trim() !== '';

  // Format last test date
  // [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen bei korruptem ISO.
  let lastTestDisplay: string | null = null;
  if (settings.smtp_last_test_at) {
    try {
      lastTestDisplay = parseLocalISO(settings.smtp_last_test_at).toLocaleString('de-DE', {
        dateStyle: 'short',
        timeStyle: 'short',
      });
    } catch {
      /* korruptes ISO — lastTestDisplay bleibt null */
    }
  }

  async function handlePresetChange(presetName: string) {
    setSelectedPreset(presetName);
    const preset = smtpPresets.find((p) => p.name === presetName);
    if (!preset || preset.name === 'Benutzerdefiniert') return;

    setSmtpHost(preset.host);
    setSmtpPort(String(preset.port));
    setSmtpEncryption(preset.encryption);

    // Persist to DB
    await api
      .updateSetting('smtp_host', preset.host)
      .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_host', preset.host)))
      .catch((err) => showApiError(err, 'SMTP-Host konnte nicht gespeichert werden'));
    await api
      .updateSetting('smtp_port', String(preset.port))
      .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_port', String(preset.port))))
      .catch((err) => showApiError(err, 'SMTP-Port konnte nicht gespeichert werden'));
    await api
      .updateSetting('smtp_encryption', preset.encryption)
      .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_encryption', preset.encryption)))
      .catch((err) => showApiError(err, 'Verschlüsselung konnte nicht gespeichert werden'));
    refresh();
  }

  async function handleEncryptionChange(enc: string) {
    setSmtpEncryption(enc);
    // Auto-suggest port based on encryption
    const suggestedPort = enc === 'SSL' ? '465' : enc === 'STARTTLS' ? '587' : smtpPort;
    setSmtpPort(suggestedPort);
    await api
      .updateSetting('smtp_encryption', enc)
      .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_encryption', enc)))
      .catch((err) => showApiError(err, 'Verschlüsselung konnte nicht gespeichert werden'));
    await api
      .updateSetting('smtp_port', suggestedPort)
      .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_port', suggestedPort)))
      .catch((err) => showApiError(err, 'SMTP-Port konnte nicht gespeichert werden'));
    refresh();
  }

  async function handleSendTest() {
    if (!canTest) return;
    setTestStatus({ phase: 'connecting' });

    // Show "connecting" for 1 second, then switch to "sending"
    sendingTimerRef.current = window.setTimeout(() => {
      sendingTimerRef.current = null;
      if (isMountedRef.current) setTestStatus({ phase: 'sending' });
    }, 1000);

    function clearSendingTimer() {
      if (sendingTimerRef.current !== null) {
        window.clearTimeout(sendingTimerRef.current);
        sendingTimerRef.current = null;
      }
    }

    try {
      const result = await api.sendTestEmail(recipientEmail);
      clearSendingTimer();
      if (!isMountedRef.current) return;
      setTestStatus({ phase: 'success', message: result });

      // Persist last test metadata
      const now = new Date().toISOString();
      await api
        .updateSetting('smtp_last_test_at', now)
        .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_last_test_at', now)))
        .catch((err) => showApiError(err, 'Einstellung konnte nicht gespeichert werden'));
      await api
        .updateSetting('smtp_last_test_ok', '1')
        .then(() => applyLocalSettingsPatch(settingsPatchFor('smtp_last_test_ok', '1')))
        .catch((err) => showApiError(err, 'Einstellung konnte nicht gespeichert werden'));
      if (isMountedRef.current) refresh();
    } catch (err) {
      clearSendingTimer();
      if (!isMountedRef.current) return;
      const raw = typeof err === 'string' ? err : String(err);
      // Make error human-friendly
      let friendly: string;
      if (raw.includes('Connection refused')) {
        friendly = `Verbindung fehlgeschlagen: Server nicht erreichbar (Connection refused auf Port ${smtpPort})`;
      } else if (raw.includes('authentication') || raw.includes('535')) {
        friendly = 'Authentifizierung fehlgeschlagen: Benutzername oder Passwort falsch';
      } else if (raw.toLowerCase().includes('tls') || raw.includes('SSL')) {
        friendly = `TLS/SSL-Fehler: ${raw}`;
      } else {
        friendly = raw;
      }
      setTestStatus({ phase: 'error', message: friendly });
    }
  }

  async function handleAutoSendToggle(checked: boolean) {
    try {
      await api.updateSetting('auto_send_mail_on_sync', checked ? '1' : '0');
      applyLocalSettingsPatch({ auto_send_mail_on_sync: checked ? 1 : 0 });
    } catch (err) {
      showApiError(err, 'Einstellung konnte nicht gespeichert werden');
    }
    refresh();
  }

  return (
    <div className="space-y-8">
      {/* Section: Auto-Send on Sync */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Automatischer E-Mail-Versand
        </h3>

        <div className="max-w-sm space-y-1.5">
          <label className="flex items-center gap-3 cursor-pointer">
            <input
              type="checkbox"
              checked={settings.auto_send_mail_on_sync === 1}
              onChange={(e) => handleAutoSendToggle(e.target.checked)}
              className="h-4 w-4 rounded border-border text-primary focus:ring-primary accent-primary"
            />
            <span className="text-sm font-medium text-foreground">
              E-Mails bei Synchronisierung automatisch versenden
            </span>
          </label>
          <p className="text-xs text-muted-foreground ml-7">
            Beim Klick auf den Sync-Button werden automatisch E-Mail-Einladungen für neue und
            geänderte Termine versendet.
          </p>
        </div>
      </section>

      {/* Section: SMTP-Server */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          SMTP-Server
        </h3>

        <div className="max-w-sm space-y-4">
          {/* Preset selector */}
          <div className="space-y-1.5">
            <Label className="text-sm font-medium text-foreground">E-Mail-Anbieter</Label>
            <Select value={selectedPreset} onValueChange={handlePresetChange}>
              <SelectTrigger>
                <SelectValue placeholder="Anbieter auswahlen..." />
              </SelectTrigger>
              <SelectContent>
                {smtpPresets.map((preset) => (
                  <SelectItem key={preset.name} value={preset.name}>
                    {preset.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="text-xs text-muted-foreground">
              Preset auswahlen, um Host, Port und Verschlusselung automatisch auszufullen.
            </p>
          </div>

          {/* SMTP Host */}
          <SettingsField
            label="SMTP-Host"
            settingsKey="smtp_host"
            value={smtpHost}
            placeholder="z.B. smtp.gmail.com"
            onValueChange={setSmtpHost}
          />

          {/* Encryption */}
          <div className="space-y-1.5">
            <Label className="text-sm font-medium text-foreground">Verschlusselung</Label>
            <Select value={smtpEncryption} onValueChange={handleEncryptionChange}>
              <SelectTrigger>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="STARTTLS">STARTTLS (empfohlen, Port 587)</SelectItem>
                <SelectItem value="SSL">SSL/TLS (Port 465)</SelectItem>
                <SelectItem value="NONE">Keine (nur lokal)</SelectItem>
              </SelectContent>
            </Select>
          </div>

          {/* Port */}
          <SettingsField
            label="Port"
            settingsKey="smtp_port"
            value={smtpPort}
            type="number"
            placeholder="587"
            onValueChange={setSmtpPort}
          />

          {/* SMTP User */}
          <SettingsField
            label="Benutzername"
            settingsKey="smtp_user"
            value={smtpUserLocal}
            placeholder="z.B. max@gmail.com"
            onValueChange={setSmtpUserLocal}
          />

          {/* SMTP Password (M-15: plaintext fetched on demand via eye-click) */}
          <SettingsField
            label="Passwort"
            settingsKey="smtp_password"
            value={smtpPasswordLocal}
            type="password"
            placeholder="App-Passwort oder SMTP-Passwort"
            onValueChange={setSmtpPasswordLocal}
            revealKey="smtp_password"
            state={settings.smtp_password_state}
          />

          {/* App-Passwort Hinweis */}
          <div className="flex items-start gap-2 rounded-md border border-sky-400/30 bg-sky-50 px-3 py-2.5 text-sky-800 dark:bg-sky-900/20 dark:border-sky-600 dark:text-sky-200">
            <Info size={15} className="flex-shrink-0 mt-0.5" />
            <div className="text-xs leading-relaxed">
              <p className="font-medium mb-1">Verwende ein App-spezifisches Passwort</p>
              <p>
                Die meisten E-Mail-Anbieter erfordern ein spezielles App-Passwort statt deines
                normalen Login-Passworts.
              </p>
              <div className="mt-1.5 space-y-0.5">
                <button
                  type="button"
                  onClick={() => openUrl('https://appleid.apple.com/account/manage')}
                  className="underline hover:no-underline block text-left cursor-pointer"
                >
                  iCloud App-Passwort erstellen
                </button>
                <button
                  type="button"
                  onClick={() => openUrl('https://myaccount.google.com/apppasswords')}
                  className="underline hover:no-underline block text-left cursor-pointer"
                >
                  Gmail App-Passwort erstellen
                </button>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Section: Test-E-Mail */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Test-E-Mail
        </h3>

        <div className="max-w-sm space-y-3">
          {/* Recipient field */}
          <div className="space-y-1.5">
            <Label htmlFor="test-recipient" className="text-sm font-medium text-foreground">
              Empfanger
            </Label>
            <Input
              id="test-recipient"
              type="email"
              value={recipientEmail}
              onChange={(e) => setRecipientEmail(e.target.value)}
              placeholder="empfanger@example.de"
              className="focus-visible:ring-[var(--color-mint)] focus-visible:ring-offset-0"
            />
          </div>

          {/* Send button */}
          <Button
            onClick={handleSendTest}
            disabled={
              !canTest || testStatus.phase === 'connecting' || testStatus.phase === 'sending'
            }
            className="w-full bg-primary text-primary-foreground hover:bg-primary/90 font-semibold disabled:opacity-40 disabled:cursor-not-allowed"
          >
            {testStatus.phase === 'connecting' || testStatus.phase === 'sending' ? (
              <span className="flex items-center gap-2">
                <Loader2 size={15} className="animate-spin" />
                {testStatus.phase === 'connecting' ? 'Verbinde...' : 'Sende...'}
              </span>
            ) : (
              'Test-E-Mail senden'
            )}
          </Button>

          {/* Inline progress/result */}
          {testStatus.phase === 'success' && (
            <div className="flex items-start gap-2 text-green-400 text-sm">
              <Check size={16} className="mt-0.5 shrink-0" />
              <span>{testStatus.message}</span>
            </div>
          )}
          {testStatus.phase === 'error' && (
            <div className="text-red-400 text-sm">
              <span className="font-medium">Fehler: </span>
              {testStatus.message}
            </div>
          )}

          {/* Last test timestamp */}
          {lastTestDisplay && (
            <p className="text-xs text-muted-foreground">
              Letzter erfolgreicher Test: {lastTestDisplay}
            </p>
          )}

          {/* Hint when button is disabled */}
          {!canTest &&
            (settings.smtp_password_state === 'unreadable' && smtpPasswordLocal.trim() === '' ? (
              <p className="text-xs text-muted-foreground">
                Das gespeicherte SMTP-Passwort ist auf diesem Rechner nicht lesbar. Bitte neu
                eingeben, um eine Test-E-Mail zu senden.
              </p>
            ) : (
              <p className="text-xs text-muted-foreground">
                Alle SMTP-Felder (Host, Port, Benutzer, Passwort) und ein Empfanger mussen
                ausgefullt sein.
              </p>
            ))}
        </div>
      </section>
    </div>
  );
}

import { useState, useEffect, useRef } from 'react';
import { Check, Info, Loader2 } from 'lucide-react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { Settings, api, type SmtpChange, type SmtpEncryption } from '@/lib/api';
import { parseLocalISO } from '@/lib/dates';
import { useSettings } from '@/hooks/useSettings';
import { settingsPatchFor } from '@/lib/settingsPatch';
import {
  freeHost,
  rememberUnreadable,
  rememberUntrustedHost,
  untrustedSnapshot,
} from '@/lib/untrustedHosts';
import { SettingsField } from './SettingsField';
import { ServerConfirmBox } from './ServerConfirmBox';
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

/** Die drei Werte, die gemeinsam gespeichert und bestätigt werden. */
interface SmtpServerValues {
  host: string;
  port: string;
  encryption: string;
}

const ENCRYPTION_NAMES: Record<string, string> = {
  SSL: 'SSL/TLS',
  STARTTLS: 'STARTTLS',
  NONE: 'ohne Verschlüsselung',
};

/** Was zusammen geladen wird: die drei Werte und der Stand zum Server. */
type ServerSettings = Pick<Settings, 'smtp_host' | 'smtp_port' | 'smtp_encryption' | 'smtp_server'>;

function serverValues(settings: ServerSettings): SmtpServerValues {
  return {
    host: settings.smtp_host,
    port: String(settings.smtp_port),
    encryption: settings.smtp_encryption,
  };
}

/** Schreibweisen desselben Hosts zusammenfassen (Großschreibung, Punycode, Schlusspunkt). */
function normalizedHost(host: string): string {
  let name = host.trim().toLowerCase();
  // IPv6 mit und ohne Klammern ist derselbe Host.
  if (name.includes(':') && !name.startsWith('[')) name = `[${name}]`;
  try {
    name = new URL(`http://${name}`).hostname;
  } catch {
    // Ungültige Eingabe: Text vergleichen.
  }
  return name.replace(/\.+$/, '');
}

/** D-25: merkt geladene, nicht bestätigte Mailserver. */
function rememberUntrusted(settings: ServerSettings) {
  if (settings.smtp_server.state !== 'unconfirmed') return;
  for (const host of [settings.smtp_host, settings.smtp_server.host]) {
    const name = normalizedHost(host);
    if (name) rememberUntrustedHost('smtp', name);
  }
  // Ein ungültiger Host lässt sich nicht sicher wiedererkennen.
  if (!settings.smtp_server.host_valid) rememberUnreadable('smtp');
}

const KEYS = ['host', 'port', 'encryption'] as const;

function sameServer(a: SmtpServerValues, b: SmtpServerValues): boolean {
  return a.host === b.host && a.port === b.port && a.encryption === b.encryption;
}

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
  const { applyLocalSettingsPatch, refreshSettings } = useSettings();

  // Local mirror of SMTP fields — updated by preset selection and onValueChange callbacks.
  // D-25: die Refs tragen den sichtbaren Stand (current) und den zuletzt geladenen oder
  // gespeicherten (base). Gesendet wird immer der sichtbare.
  const [shown, setShown] = useState(() => {
    rememberUntrusted(settings);
    return serverValues(settings);
  });
  const { host: smtpHost, port: smtpPort, encryption: smtpEncryption } = shown;
  const currentRef = useRef(shown);
  const baseRef = useRef(shown);
  const saveChainRef = useRef<Promise<void>>(Promise.resolve());
  // Nur echte Eingabe, Anbieter- oder Verschlüsselungswahl setzt den Merker.
  const dirtyRef = useRef({ host: false, port: false, encryption: false });
  const loadCountRef = useRef(0);
  // Zählt gelungene Saves; die Felder verwerfen dann ihre alte Fehlermeldung.
  const [savedCount, setSavedCount] = useState(0);
  // Gewählter Anbieter, dessen Speichern noch nicht gelungen ist.
  const pendingPresetRef = useRef<SmtpServerValues | null>(null);

  function show(patch: Partial<SmtpServerValues>) {
    for (const key of KEYS) if (key in patch) dirtyRef.current[key] = true;
    currentRef.current = { ...currentRef.current, ...patch };
    setShown(currentRef.current);
  }

  // Neu geladene Werte erscheinen je Feld, außer dort steht eine ungespeicherte Eingabe.
  // Hängt nur an den Server-Werten: Ein Patch eines anderen Feldes trägt noch den alten
  // Server und holte sonst den eben gespeicherten zurück. Nach jedem Nachladen ist
  // `smtp_server` ein neues Objekt.
  const { smtp_host, smtp_port, smtp_encryption, smtp_server } = settings;
  useEffect(() => {
    loadCountRef.current += 1;
    const server = { smtp_host, smtp_port, smtp_encryption, smtp_server };
    rememberUntrusted(server);
    const loaded = serverValues(server);
    const next = { ...currentRef.current };
    for (const key of KEYS) {
      if (next[key] === loaded[key]) dirtyRef.current[key] = false;
      if (!dirtyRef.current[key]) next[key] = loaded[key];
    }
    currentRef.current = next;
    baseRef.current = loaded;
    setShown(next);
  }, [smtp_host, smtp_port, smtp_encryption, smtp_server]);
  // Track user/password to determine if test button should be enabled.
  // M-15: the plaintext password is no longer sent with settings; start empty
  // and rely on settings.smtp_password_state to know a secret is already stored.
  const [smtpUserLocal, setSmtpUserLocal] = useState(settings.smtp_user);
  const [smtpPasswordLocal, setSmtpPasswordLocal] = useState('');
  // Ein vor dem Reiterwechsel begonnenes Speichern kann erst jetzt fertig werden.
  useEffect(() => {
    setSmtpUserLocal(settings.smtp_user);
  }, [settings.smtp_user]);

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

  // Der Empfänger folgt der Absender-E-Mail, bis er selbst geändert wird; leer füllt er sich.
  const recipientTypedRef = useRef(false);
  useEffect(() => {
    const organizer = settings.organizer_email;
    if (!recipientTypedRef.current || (organizer && recipientEmail === '')) {
      setRecipientEmail(organizer);
    }
  }, [settings.organizer_email, recipientEmail]);

  // Is the test button enabled?
  const canTest =
    settings.smtp_server.state !== 'unconfirmed' &&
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

  async function refreshBoth() {
    refresh();
    await refreshSettings();
  }

  /** `false`: nichts zu speichern. */
  async function persistServer(values: SmtpServerValues, trigger: SmtpChange): Promise<boolean> {
    const base = baseRef.current;
    const edited = (key: (typeof KEYS)[number]) =>
      dirtyRef.current[key] && values[key] !== base[key];
    // Ohne echte Änderung nichts senden: sonst bestätigte ein Fokuswechsel fremde Werte.
    if (trigger !== 'preset' && !KEYS.some(edited)) return false;

    const pending = pendingPresetRef.current;
    let changed: SmtpChange = trigger;
    if (trigger !== 'preset') {
      if (pending && sameServer(values, pending)) changed = 'preset';
      else if (edited('host')) {
        // D-25: ein unbestätigt geladener Host wird durch Zurücktippen nicht zur Wahl.
        changed = untrustedSnapshot('smtp').has(normalizedHost(values.host)) ? 'port' : 'host';
      } else if (trigger === 'host') changed = edited('port') ? 'port' : 'encryption';
    }

    const loads = loadCountRef.current;
    await api.saveSmtpServer(
      values.host,
      values.port,
      values.encryption as SmtpEncryption,
      changed,
    );
    for (const key of KEYS) {
      if (currentRef.current[key] === values[key]) dirtyRef.current[key] = false;
    }
    if (loadCountRef.current === loads) baseRef.current = values;
    pendingPresetRef.current = null;
    setSavedCount((n) => n + 1);
    void refreshBoth();
    return true;
  }

  // Eine Kette, damit sich die Aufrufe nicht überholen. Die Werte gelten vom Zeitpunkt
  // der Nutzeraktion, nicht vom Zeitpunkt der Ausführung.
  function saveServer(trigger: SmtpChange): Promise<boolean> {
    const values = currentRef.current;
    const run = saveChainRef.current.then(() => persistServer(values, trigger));
    saveChainRef.current = run.then(
      () => {},
      () => {},
    );
    return run;
  }

  async function handlePresetChange(presetName: string) {
    setSelectedPreset(presetName);
    const preset = smtpPresets.find((p) => p.name === presetName);
    if (!preset || preset.name === 'Benutzerdefiniert') return;

    const values = {
      host: preset.host,
      port: String(preset.port),
      encryption: preset.encryption,
    };
    show(values);
    pendingPresetRef.current = values;
    try {
      await saveServer('preset');
    } catch (err) {
      // Zurücksetzen, damit derselbe Anbieter erneut gewählt werden kann.
      setSelectedPreset('Benutzerdefiniert');
      showApiError(err, 'SMTP-Server konnte nicht gespeichert werden');
    }
  }

  async function handleEncryptionChange(enc: string) {
    // Auto-suggest port based on encryption
    const port = enc === 'SSL' ? '465' : enc === 'STARTTLS' ? '587' : currentRef.current.port;
    show(port === currentRef.current.port ? { encryption: enc } : { encryption: enc, port });
    try {
      await saveServer('encryption');
    } catch (err) {
      showApiError(err, 'SMTP-Server konnte nicht gespeichert werden');
    }
  }

  // ---- D-25: Server sehen und bestätigen ----

  const server = settings.smtp_server;
  const unconfirmed = server.state === 'unconfirmed';
  const portValid = server.port >= 1 && server.port <= 65535;
  const encryptionValid = server.encryption in ENCRYPTION_NAMES;
  const confirmable = server.host_valid && portValid && encryptionValid;
  const serverNote = [
    server.encryption === 'NONE' &&
      'Ohne Verschlüsselung gehen Passwort und E-Mails lesbar durchs Netz.',
    !server.host_valid && 'Der Hostname ist ungültig. Bitte trage ihn unten neu ein.',
    !portValid && `Der Port ${server.port} ist ungültig. Bitte trage den Port neu ein.`,
    !encryptionValid &&
      'Die Verschlüsselung ist unbekannt. Bitte wähle die Verschlüsselung unten neu.',
  ]
    .filter(Boolean)
    .join(' ');

  async function handleConfirmServer() {
    try {
      await api.confirmSmtpServer(server.host, server.port, server.encryption);
      freeHost('smtp', normalizedHost(server.host));
      freeHost('smtp', normalizedHost(settings.smtp_host));
    } catch (err) {
      showApiError(err, 'Server konnte nicht bestätigt werden');
    }
    await refreshBoth();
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
      // Lehnt das Backend den Server ab, erscheint so sofort der Kasten.
      void refreshBoth();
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
          {unconfirmed && (
            <ServerConfirmBox
              servers={[
                `${server.host} · Port ${server.port} · ${
                  ENCRYPTION_NAMES[server.encryption] ?? server.encryption
                }`,
              ]}
              note={serverNote || undefined}
              onConfirm={confirmable ? handleConfirmServer : undefined}
              exitLabel="Einstellungen ändern"
              onExit={() => document.getElementById('field-smtp_host')?.focus()}
            />
          )}
          {server.session_only && (
            <p className="text-xs text-amber-700 dark:text-amber-300">
              Die Bestätigung ließ sich nicht speichern und gilt nur bis zum Beenden von BandCal.
            </p>
          )}

          {/* Preset selector */}
          <div className="space-y-1.5">
            <Label className="text-sm font-medium text-foreground">E-Mail-Anbieter</Label>
            <Select value={selectedPreset} onValueChange={handlePresetChange}>
              <SelectTrigger>
                <SelectValue placeholder="Anbieter auswählen..." />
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
              Preset auswählen, um Host, Port und Verschlüsselung automatisch auszufüllen.
            </p>
          </div>

          {/* SMTP Host */}
          <SettingsField
            label="SMTP-Host"
            settingsKey="smtp_host"
            value={smtpHost}
            placeholder="z.B. smtp.gmail.com"
            onValueChange={(host) => show({ host })}
            save={() => saveServer('host')}
            resetErrorKey={savedCount}
          />

          {/* Encryption */}
          <div className="space-y-1.5">
            <Label className="text-sm font-medium text-foreground">Verschlüsselung</Label>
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
            onValueChange={(port) => show({ port })}
            save={() => saveServer('port')}
            resetErrorKey={savedCount}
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
              Empfänger
            </Label>
            <Input
              id="test-recipient"
              type="email"
              value={recipientEmail}
              onChange={(e) => {
                recipientTypedRef.current = true;
                setRecipientEmail(e.target.value);
              }}
              placeholder="name@example.de"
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
            (unconfirmed ? (
              <p className="text-xs text-muted-foreground">
                Der Mailserver ist noch nicht bestätigt. Bitte bestätige ihn oben, um eine
                Test-E-Mail zu senden.
              </p>
            ) : settings.smtp_password_state === 'unreadable' && smtpPasswordLocal.trim() === '' ? (
              <p className="text-xs text-muted-foreground">
                Das gespeicherte SMTP-Passwort ist auf diesem Rechner nicht lesbar. Bitte neu
                eingeben, um eine Test-E-Mail zu senden.
              </p>
            ) : (
              <p className="text-xs text-muted-foreground">
                Alle SMTP-Felder (Host, Port, Benutzer, Passwort) und ein Empfänger müssen
                ausgefüllt sein.
              </p>
            ))}
        </div>
      </section>
    </div>
  );
}

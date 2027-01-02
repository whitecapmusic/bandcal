import { useState, useEffect, useRef } from 'react';
import { AlertDialog } from 'radix-ui';
import { Cloud, Check, Loader2, ExternalLink, Unplug, Upload, TriangleAlert } from 'lucide-react';
import { toast } from 'sonner';
import { openUrl } from '@tauri-apps/plugin-opener';
import { api, type Settings, type CalendarInfo } from '@/lib/api';
import { parseLocalISO } from '@/lib/dates';
import { useSettings } from '@/hooks/useSettings';
import { runAfterPendingDeletes } from '@/lib/pendingDeletes';
import { settingsPatchFor } from '@/lib/settingsPatch';
import {
  freeHost,
  ownCaldavSaves,
  rememberUnreadable,
  rememberUntrustedHost,
  untrustedSnapshot,
} from '@/lib/untrustedHosts';
import { ServerConfirmBox } from './ServerConfirmBox';

// MED-041: server-supplied calendar colors are rendered via inline backgroundColor.
// Reject anything that isn't a strict 6-digit hex and fall back to a neutral grey
// so a malformed/exotic value can never become arbitrary CSS.
const HEX6_RE = /^#[0-9A-Fa-f]{6}$/;
const COLOR_FALLBACK = '#6B7280';
function safeCalendarColor(raw: string | null | undefined): string {
  if (!raw) return COLOR_FALLBACK;
  const candidate = raw.slice(0, 7);
  return HEX6_RE.test(candidate) ? candidate : COLOR_FALLBACK;
}
import { SettingsField } from './SettingsField';
import { Button } from '@/components/ui/button';
import { Label } from '@/components/ui/label';

// D-10: Sperrtermine, die im bisherigen Kalender stehen geblieben sind.
function remainingText(remaining: number): string {
  const subject = remaining === 1 ? '1 Eintrag konnte' : `${remaining} Einträge konnten`;
  return `${subject} im alten Sperrtermin-Kalender nicht gelöscht werden. Bitte dort bei Bedarf von Hand entfernen.`;
}

// D-33/D-34: Kopien gelöschter Termine, die im bisherigen Kalender stehen geblieben sind.
function remainingEventsText(count: number): string {
  const subject =
    count === 1
      ? '1 Eintrag eines gelöschten oder abgesagten Termins steht'
      : `${count} Einträge gelöschter oder abgesagter Termine stehen`;
  return `${subject} noch im bisherigen iCloud-Kalender. Bitte dort bei Bedarf von Hand entfernen.`;
}

// D-33: Das Backend nennt die Zahl nur einmal, direkt beim Kontowechsel.
function warnAccountChanged(count: number) {
  if (count > 0) {
    toast.warning('iCloud-Konto gewechselt', {
      description: remainingEventsText(count),
      duration: Infinity,
    });
  }
}

const DEFAULT_CALDAV_URL = 'https://caldav.icloud.com';

function parseUrl(url: string): URL | null {
  try {
    return new URL(url);
  } catch {
    return null;
  }
}

/** Nur Schema, Host und Port: ohne Benutzer, Passwort und Pfad. `null` ohne https. */
function serverOrigin(url: string): string | null {
  const parsed = parseUrl(url);
  return parsed?.protocol === 'https:' ? parsed.origin : null;
}

/**
 * Der Host ohne Port und Schlusspunkt: was derselbe Server bleibt. Nur bei http(s): Bei
 * anderen Schemata normalisiert der Parser den Host nicht, sie gelten als nicht lesbar.
 */
function serverHost(url: string): string | null {
  const parsed = parseUrl(url);
  if (parsed?.protocol !== 'https:' && parsed?.protocol !== 'http:') return null;
  return parsed.hostname.replace(/\.+$/, '') || null;
}

/** D-25: merkt eine geladene, nicht bestätigte und nicht selbst gespeicherte Adresse. */
function rememberUntrusted(settings: Pick<Settings, 'caldav_url' | 'caldav_server'>) {
  const url = settings.caldav_url;
  if (settings.caldav_server.entered_confirmed || ownCaldavSaves.has(url) || !url.trim()) return;
  const host = serverHost(url);
  if (host) rememberUntrustedHost('caldav', host);
  else rememberUnreadable('caldav');
}

interface CalDavSectionProps {
  settings: Settings;
  onRefresh: () => void;
}

/** D-25: die Bestätigung ließ sich nicht in die Datei schreiben. */
function SessionOnlyNote() {
  return (
    <p className="text-xs text-amber-700 dark:text-amber-300">
      Die Bestätigung ließ sich nicht speichern und gilt nur bis zum Beenden von BandCal.
    </p>
  );
}

export function CalDavSection({ settings, onRefresh }: CalDavSectionProps) {
  // AUD-017: patch the global SettingsContext directly after a successful
  // connect/disconnect so Header.tsx's autoSendEnabled-Memo reflects
  // caldav_connected without an app restart.
  const { applyLocalSettingsPatch, refreshSettings } = useSettings();

  const isConnected = settings.caldav_connected === 1;

  // Local state for input fields (not-connected mode).
  // M-15: the plaintext password is no longer sent with settings; start empty
  // and rely on settings.caldav_password_state (eye-click / handleTest reveal it).
  const [caldavUrl, setCaldavUrlState] = useState(settings.caldav_url || DEFAULT_CALDAV_URL);
  const [username, setUsernameState] = useState(settings.caldav_username);
  const [password, setPassword] = useState('');
  // Aktueller Stand der Felder und der zuletzt geladene oder gespeicherte.
  const currentRef = useRef({ url: caldavUrl, username });
  const baseRef = useRef({ url: caldavUrl, username });
  // Nur echte Eingabe setzt den Merker; die Basis allein sagt nichts darüber.
  const dirtyRef = useRef({ url: false, username: false });
  const loadCountRef = useRef(0);
  // D-25: die selbst getippte Adresse und die Hosts, die nie als eigene Eingabe gelten.
  const [typedUrl, setTypedUrl] = useState<string | null>(null);
  const [untrusted, setUntrusted] = useState(() => {
    rememberUntrusted(settings);
    return untrustedSnapshot('caldav');
  });

  function setCaldavUrl(value: string) {
    currentRef.current.url = value;
    setCaldavUrlState(value);
  }

  function setUsername(value: string) {
    currentRef.current.username = value;
    setUsernameState(value);
  }

  // [FE-BUG-01 / D-03] Re-sync local input state when settings reload. Ein Wert wird
  // nur übernommen, wenn keine ungespeicherte Eingabe im Feld steht. Hängt auch an
  // `caldav_server`: Nach jedem Nachladen ist das ein neues Objekt, so ist auch ein alter
  // Einzelwert nach einem Speichern ein neuer Stand. Patches anderer Felder zählen nicht.
  // The password is intentionally NOT synced here (M-15: not present in the payload).
  const { caldav_url, caldav_username, caldav_server } = settings;
  useEffect(() => {
    loadCountRef.current += 1;
    const loaded = {
      url: caldav_url || DEFAULT_CALDAV_URL,
      username: caldav_username,
    };
    for (const key of ['url', 'username'] as const) {
      if (isConnected || currentRef.current[key] === loaded[key]) dirtyRef.current[key] = false;
      if (!dirtyRef.current[key]) currentRef.current[key] = loaded[key];
    }
    setCaldavUrlState(currentRef.current.url);
    setUsernameState(currentRef.current.username);
    baseRef.current = loaded;
    rememberUntrusted({ caldav_url, caldav_server });
    setUntrusted(untrustedSnapshot('caldav'));
  }, [caldav_url, caldav_username, caldav_server, isConnected]);

  // Test state — split per async flow so concurrent runs (event-cal test +
  // blocker-cal load) cannot unlock one button while the other is still in
  // flight.
  const [isTestingEventCal, setIsTestingEventCal] = useState(false);
  const [isTestingBlockerCal, setIsTestingBlockerCal] = useState(false);
  const [calendars, setCalendars] = useState<CalendarInfo[] | null>(null);
  const [selectedCalendar, setSelectedCalendar] = useState<string | null>(null);
  const [isConnecting, setIsConnecting] = useState(false);

  // Blocker calendar selection state
  const [showBlockerPicker, setShowBlockerPicker] = useState(false);
  const [selectedBlockerCalendar, setSelectedBlockerCalendar] = useState<string | null>(null);
  const [isConnectingBlocker, setIsConnectingBlocker] = useState(false);

  // Push/sync state
  const [isPushingEvents, setIsPushingEvents] = useState(false);
  const [isPushingBlockers, setIsPushingBlockers] = useState(false);

  // Disconnect dialog
  const [disconnectOpen, setDisconnectOpen] = useState(false);
  const [isDisconnecting, setIsDisconnecting] = useState(false);

  // Format last test date (same pattern as SMTP)
  // [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen bei korruptem ISO.
  let lastTestDisplay: string | null = null;
  if (settings.caldav_last_test_at) {
    try {
      lastTestDisplay = parseLocalISO(settings.caldav_last_test_at).toLocaleString('de-DE', {
        dateStyle: 'short',
        timeStyle: 'short',
      });
    } catch {
      /* korruptes ISO — lastTestDisplay bleibt null */
    }
  }

  // ---- D-25: Server sehen und bestätigen ----

  const server = settings.caldav_server;
  const unconfirmed = isConnected && server.state === 'unconfirmed';
  // Beide Origins, wenn sie sich unterscheiden, sonst eine.
  const servers = [...new Set([server.entered, server.home].filter((s): s is string => !!s))];

  // Verbindungsformular: Ohne Rückfrage geht das Passwort nur an Apple oder an eine
  // getippte Adresse, deren Host nicht unbestätigt aus der Datenbank kam. Ein Zeichen
  // mehr oder ein anderer Pfad macht eine geladene Adresse nicht zur eigenen.
  const visibleOrigin = serverOrigin(caldavUrl);
  const visibleHost = serverHost(caldavUrl);
  const ownAddress =
    visibleOrigin !== null &&
    (visibleOrigin === DEFAULT_CALDAV_URL ||
      (caldavUrl === typedUrl && visibleHost !== null && !untrusted.has(visibleHost)));
  const storedConfirmed =
    server.entered_confirmed &&
    visibleOrigin !== null &&
    visibleOrigin === serverOrigin(settings.caldav_url);
  // Ohne lesbare https-Adresse gibt es nichts anzuzeigen und damit nichts zu bestätigen.
  const needsConfirm = !ownAddress && !storedConfirmed && visibleOrigin !== null;
  const unreadableAddress = visibleOrigin === null && caldavUrl !== typedUrl;

  async function reloadSettings() {
    onRefresh();
    await refreshSettings();
  }

  async function handleConfirmServer() {
    if (!server.entered || !server.home) return;
    try {
      await api.confirmCaldavServer(server.entered, server.home);
      const host = serverHost(server.entered);
      if (host) freeHost('caldav', host);
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Server konnte nicht bestätigt werden';
      toast.error(msg, { duration: Infinity });
    }
    await reloadSettings();
  }

  async function saveLoginField(key: 'caldav_url' | 'caldav_username', value: string) {
    const field = key === 'caldav_url' ? 'url' : 'username';
    if (!dirtyRef.current[field] || value === baseRef.current[field]) return false;
    const loads = loadCountRef.current;
    const host = field === 'url' ? serverHost(value) : null;
    // Schon vor dem Speichern: ein Nachladen dazwischen soll sie nicht als fremd merken.
    const own = field === 'url' && !(host && untrustedSnapshot('caldav').has(host));
    if (own) ownCaldavSaves.add(value);
    try {
      // G4: Server und Benutzername wechseln das Konto.
      warnAccountChanged(
        await runAfterPendingDeletes('abort', () => api.updateSetting(key, value)),
      );
    } catch (err) {
      if (own) ownCaldavSaves.delete(value);
      throw err;
    }
    const patch = settingsPatchFor(key, value);
    // Die Bestätigung galt der alten Adresse; das Nachladen liefert den echten Stand.
    if (field === 'url' && serverOrigin(value) !== serverOrigin(settings.caldav_url)) {
      patch.caldav_server = { ...settings.caldav_server, entered_confirmed: false };
    }
    applyLocalSettingsPatch(patch);
    markSaved(field, value, loads);
    void reloadSettings();
    return true;
  }

  /** Nach einem Speichern: die Basis nur setzen, wenn seitdem nichts nachgeladen wurde. */
  function markSaved(field: 'url' | 'username', value: string, loads: number) {
    if (currentRef.current[field] === value) dirtyRef.current[field] = false;
    if (loadCountRef.current === loads) baseRef.current[field] = value;
  }

  // ---- Not connected: test + connect flow ----

  async function handleTest() {
    // M-15: if the user didn't type a new password but one is stored, fetch the
    // stored secret on demand rather than requiring a re-type.
    // Die Sperre der Felder muss schon vor dem ersten await greifen.
    setIsTestingEventCal(true);
    // D-25: gilt für die Adresse, die beim Klick sichtbar ist.
    const serverConfirmed = ownAddress || needsConfirm;
    const loads = loadCountRef.current;
    let pw = password;
    if (!pw.trim() && settings.caldav_password_state === 'set') {
      try {
        pw = await api.revealPassword('caldav_password');
      } catch {
        // fall through to the empty-field guard below
      }
    }
    if (!caldavUrl.trim() || !username.trim() || !pw.trim()) {
      setIsTestingEventCal(false);
      return;
    }
    setCalendars(null);
    setSelectedCalendar(null);

    try {
      const result = await runAfterPendingDeletes('abort', () =>
        api.testCaldavConnection(caldavUrl, username, pw, serverConfirmed),
      );
      warnAccountChanged(result.remainingEventCopies);
      // Der Test hat diese Zugangsdaten gespeichert und das Ziel bestätigt.
      markSaved('url', caldavUrl, loads);
      markSaved('username', username, loads);
      if (needsConfirm && visibleHost) freeHost('caldav', visibleHost);
      void reloadSettings();
      // Filter to only calendars that support VEVENT
      const veventCalendars = result.calendars.filter((c) => c.supportsVevent);
      setCalendars(veventCalendars);
      if (veventCalendars.length === 1) {
        setSelectedCalendar(veventCalendars[0].href);
      }
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Verbindung fehlgeschlagen';
      toast.error(msg, { duration: Infinity });
      // Lehnt das Backend den Server ab, erscheint so sofort der Kasten.
      void reloadSettings();
    } finally {
      setIsTestingEventCal(false);
    }
  }

  async function handleConnect() {
    if (!selectedCalendar || !calendars) return;
    const cal = calendars.find((c) => c.href === selectedCalendar);
    if (!cal) return;

    setIsConnecting(true);
    try {
      const response = await runAfterPendingDeletes('abort', () =>
        api.selectCaldavCalendar(cal.href, cal.displayName),
      );
      applyLocalSettingsPatch({ caldav_connected: 1, caldav_calendar_name: cal.displayName });
      const notes: string[] = [];
      if (response.remainingEventCopies > 0) {
        notes.push(remainingEventsText(response.remainingEventCopies));
      }
      if (response.syncWarning) notes.push(response.syncWarning);
      if (notes.length > 0) {
        // BE-ERR-01 / D-07 (Phase 15): kein roter Fehler -- Auswahl OK. Der erste
        // Sync ist gescheitert oder hat Warnungen gemeldet (Phase 10.1, D-09).
        toast.warning(`Bandkalender "${cal.displayName}" ausgewählt`, {
          description: notes.join(' '),
          duration: Infinity,
        });
      } else {
        toast.success(`Bandkalender "${cal.displayName}" verbunden`, { duration: 5000 });
      }
      await reloadSettings();
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Kalender konnte nicht verbunden werden';
      toast.error(msg, { duration: Infinity });
    } finally {
      setIsConnecting(false);
    }
  }

  // ---- Connected: disconnect flow ----

  async function handleDisconnect() {
    setIsDisconnecting(true);
    try {
      const { remaining, remainingEventCopies } = await runAfterPendingDeletes('abort', () =>
        api.disconnectCaldav(),
      );
      applyLocalSettingsPatch({
        caldav_connected: 0,
        caldav_calendar_name: '',
        caldav_blocker_calendar_name: '',
      });
      const notes: string[] = [];
      if (remaining > 0) notes.push(remainingText(remaining));
      if (remainingEventCopies > 0) notes.push(remainingEventsText(remainingEventCopies));
      if (notes.length > 0) {
        toast.warning('iCloud-Kalender getrennt', {
          description: notes.join(' '),
          duration: Infinity,
        });
      } else {
        toast.success('iCloud-Kalender getrennt', { duration: 5000 });
      }
      setCalendars(null);
      setSelectedCalendar(null);
      setShowBlockerPicker(false);
      setSelectedBlockerCalendar(null);
      setDisconnectOpen(false);
      await reloadSettings();
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Trennen fehlgeschlagen';
      toast.error(msg, { duration: Infinity });
    } finally {
      setIsDisconnecting(false);
    }
  }

  // ---- Connected: re-test to switch calendar ----

  async function handleRetest() {
    // D-10: an 'unreadable' password cannot be decrypted on this machine --
    // don't even attempt the reveal call, which would otherwise land in the
    // generic catch below and let the user suspect a broken CalDAV connection
    // instead of the actual cause (machine-bound encryption, e.g. a shared
    // NAS database written by another Windows user).
    if (settings.caldav_password_state === 'unreadable') {
      toast.error(
        'Das gespeicherte App-Passwort ist auf diesem Rechner nicht lesbar. Bitte oben neu eingeben, um den Kalender zu wechseln.',
        { duration: Infinity },
      );
      return;
    }

    setIsTestingEventCal(true);
    setCalendars(null);
    setSelectedCalendar(null);

    try {
      // M-15: fetch the stored CalDAV password on demand instead of reading it
      // from the (now password-free) settings payload.
      const caldavPassword = await api.revealPassword('caldav_password');
      const result = await api.testCaldavConnection(
        settings.caldav_url,
        settings.caldav_username,
        caldavPassword,
      );
      warnAccountChanged(result.remainingEventCopies);
      const veventCalendars = result.calendars.filter((c) => c.supportsVevent);
      setCalendars(veventCalendars);
      // Der Test kann einen neu gefundenen Home-Server bestätigt haben.
      void reloadSettings();
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Verbindungstest fehlgeschlagen';
      toast.error(msg, { duration: Infinity });
      void reloadSettings();
    } finally {
      setIsTestingEventCal(false);
    }
  }

  // ---- Blocker calendar: load + select ----

  async function handleLoadBlockerCalendars() {
    // D-10: same guard as handleRetest -- and crucially, don't open the
    // picker at all in the 'unreadable' state (UI-SPEC S3, third bullet).
    if (settings.caldav_password_state === 'unreadable') {
      toast.error(
        'Das gespeicherte App-Passwort ist auf diesem Rechner nicht lesbar. Bitte oben neu eingeben, um Kalender für Sperrtermine zu laden.',
        { duration: Infinity },
      );
      return;
    }

    setIsTestingBlockerCal(true);
    setShowBlockerPicker(true);
    setSelectedBlockerCalendar(null);

    try {
      // M-15: fetch the stored CalDAV password on demand (not in settings payload).
      const caldavPassword = await api.revealPassword('caldav_password');
      const result = await api.testCaldavConnection(
        settings.caldav_url,
        settings.caldav_username,
        caldavPassword,
      );
      warnAccountChanged(result.remainingEventCopies);
      setCalendars(result.calendars); // all calendars -- VEVENT filter removed for blocker picker
      void reloadSettings();
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Verbindungstest fehlgeschlagen';
      toast.error(msg, { duration: Infinity });
      setShowBlockerPicker(false);
      void reloadSettings();
    } finally {
      setIsTestingBlockerCal(false);
    }
  }

  async function handleConnectBlockerCalendar() {
    if (!selectedBlockerCalendar || !calendars) return;
    const cal = calendars.find((c) => c.href === selectedBlockerCalendar);
    if (!cal) return;

    setIsConnectingBlocker(true);
    try {
      const { remaining } = await runAfterPendingDeletes('abort', () =>
        api.selectCaldavBlockerCalendar(cal.href, cal.displayName),
      );
      const title = `Sperrtermin-Kalender "${cal.displayName}" verbunden`;
      if (remaining > 0) {
        toast.warning(title, { description: remainingText(remaining), duration: Infinity });
      } else {
        toast.success(title, { duration: 5000 });
      }
      setShowBlockerPicker(false);
      setCalendars(null);
      onRefresh();
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Kalender konnte nicht verbunden werden';
      toast.error(msg, { duration: Infinity });
    } finally {
      setIsConnectingBlocker(false);
    }
  }

  // ---- Push / Sync handlers ----

  async function handlePushEvents() {
    setIsPushingEvents(true);
    try {
      const result = await runAfterPendingDeletes('proceed', () => api.pushEventsToCaldav());
      if (result.errors.length > 0) {
        toast.warning(
          `${result.pushed} Events gepusht, ${result.errors.length} Fehler:\n${result.errors.join('\n')}`,
          { duration: Infinity },
        );
      } else {
        toast.success(
          `${result.pushed} Events in Bandkalender synchronisiert` +
            (result.deleted > 0 ? `, ${result.deleted} entfernt` : ''),
          { duration: 5000 },
        );
      }
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Sync fehlgeschlagen';
      toast.error(msg, { duration: Infinity });
    } finally {
      setIsPushingEvents(false);
    }
  }

  async function handlePushBlockers() {
    setIsPushingBlockers(true);
    try {
      const result = await runAfterPendingDeletes('proceed', () => api.pushBlockersToCaldav());
      if (result.errors.length > 0) {
        toast.warning(
          `${result.pushed} Sperrtermine gepusht, ${result.errors.length} Fehler:\n${result.errors.join('\n')}`,
          { duration: Infinity },
        );
      } else {
        toast.success(
          `${result.pushed} Sperrtermine in Kalender synchronisiert` +
            (result.deleted > 0 ? `, ${result.deleted} entfernt` : ''),
          { duration: 5000 },
        );
      }
    } catch (err) {
      const msg = typeof err === 'string' ? err : 'Sync fehlgeschlagen';
      toast.error(msg, { duration: Infinity });
    } finally {
      setIsPushingBlockers(false);
    }
  }

  // M-15: a stored password (caldav_password_state === 'set') counts —
  // handleTest reveals it on demand, so the user need not re-type it just to
  // test/connect. D-10: 'unreadable' does NOT count -- the reveal would fail.
  const canTest =
    caldavUrl.trim() !== '' &&
    username.trim() !== '' &&
    (password.trim() !== '' || settings.caldav_password_state === 'set');

  // Der Verbindungstest speichert die Zugangsdaten, mit denen er gestartet wurde.
  // Bis er fertig ist, dürfen sie weder geändert noch durch Trennen gelöscht werden.
  const isTestingConnection = isTestingEventCal || isTestingBlockerCal;

  const hasEventCalendar = settings.caldav_calendar_name !== '';
  const hasBlockerCalendar = settings.caldav_blocker_calendar_name !== '';

  return (
    <section className="space-y-6">
      {/* Section header */}
      <div className="flex items-center gap-2">
        <Cloud size={16} className="text-primary" />
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider">
          iCloud-Kalender
        </h3>
      </div>

      {isConnected ? (
        /* ================================================================ */
        /* CONNECTED STATE                                                  */
        /* ================================================================ */
        <div className="max-w-lg space-y-6">
          {unconfirmed && (
            <ServerConfirmBox
              servers={servers}
              note={
                server.entered && server.home
                  ? undefined
                  : 'Die gespeicherte Adresse ist nicht lesbar. Trenne die Verbindung und richte sie neu ein.'
              }
              onConfirm={server.entered && server.home ? handleConfirmServer : undefined}
              exitLabel="Verbindung trennen"
              onExit={() => setDisconnectOpen(true)}
              exitDisabled={isTestingConnection}
            />
          )}
          {server.session_only && <SessionOnlyNote />}

          {/* ---- D-10: 'unreadable' App-Passwort — Sackgassen-Fix (UI-SPEC S3) ---- */}
          {settings.caldav_password_state === 'unreadable' && (
            <div className="rounded-md border border-amber-500/30 bg-amber-500/10 px-4 py-3 space-y-3">
              <div className="flex gap-2">
                <TriangleAlert
                  size={16}
                  className="text-amber-600 dark:text-amber-400 shrink-0 mt-0.5"
                />
                <p className="text-xs text-amber-700 dark:text-amber-300">
                  Das gespeicherte App-Passwort ist auf diesem Rechner nicht lesbar.
                  Synchronisierung und Kalenderwechsel funktionieren erst wieder nach einer
                  Neueingabe.
                </p>
              </div>
              {/* D-25: vor der Eingabe steht immer da, wohin das Passwort geht. */}
              <div data-testid="caldav-password-target" className="text-xs text-foreground">
                <p>Dein Passwort geht an:</p>
                {servers.length > 0 ? (
                  servers.map((s) => (
                    <p key={s} className="font-mono text-sm break-all">
                      {s}
                    </p>
                  ))
                ) : (
                  <p>Kein lesbarer Server hinterlegt.</p>
                )}
              </div>
              <SettingsField
                label="App-Passwort"
                settingsKey="caldav_password"
                value={password}
                type="password"
                placeholder="xxxx-xxxx-xxxx-xxxx"
                onValueChange={setPassword}
                revealKey="caldav_password"
                state={settings.caldav_password_state}
              />
            </div>
          )}

          {/* ---- Bandkalender (Events) ---- */}
          <div className="space-y-3">
            <Label className="text-xs font-semibold text-muted-foreground uppercase tracking-wider">
              Bandkalender (Events)
            </Label>
            <div className="flex items-center gap-2 rounded-md border border-green-600/30 bg-green-950/10 px-3 py-2.5">
              <Check size={16} className="text-green-400 shrink-0" />
              <span className="text-sm font-medium text-foreground">
                {settings.caldav_calendar_name || 'Nicht ausgewählt'}
              </span>
            </div>

            {/* Calendar switcher for events */}
            {calendars && calendars.length > 0 && !showBlockerPicker ? (
              <div className="space-y-2">
                <div className="space-y-1.5">
                  {calendars.map((cal) => (
                    <label
                      key={cal.href}
                      className="flex items-center gap-2.5 rounded-md border border-border px-3 py-2 cursor-pointer hover:bg-secondary transition-colors"
                    >
                      <input
                        type="radio"
                        name="caldav-calendar-switch"
                        value={cal.href}
                        checked={selectedCalendar === cal.href}
                        onChange={() => setSelectedCalendar(cal.href)}
                        className="shrink-0"
                        style={{ accentColor: 'hsl(var(--primary))' }}
                      />
                      {cal.color && (
                        <span
                          className="w-3 h-3 rounded-full shrink-0"
                          style={{ backgroundColor: safeCalendarColor(cal.color) }}
                        />
                      )}
                      <span className="text-sm text-foreground">{cal.displayName}</span>
                    </label>
                  ))}
                </div>
                <Button
                  onClick={handleConnect}
                  disabled={!selectedCalendar || isConnecting}
                  className="w-full bg-primary text-primary-foreground hover:bg-primary/90 font-semibold disabled:opacity-40"
                >
                  {isConnecting ? (
                    <span className="flex items-center gap-2">
                      <Loader2 size={15} className="animate-spin" />
                      Wechsle...
                    </span>
                  ) : (
                    'Bandkalender wechseln'
                  )}
                </Button>
              </div>
            ) : (
              <div className="flex gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={handleRetest}
                  disabled={isTestingEventCal || isTestingBlockerCal}
                >
                  {isTestingEventCal && !showBlockerPicker ? (
                    <span className="flex items-center gap-2">
                      <Loader2 size={14} className="animate-spin" />
                      Lade...
                    </span>
                  ) : (
                    'Kalender wechseln'
                  )}
                </Button>

                {hasEventCalendar && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={handlePushEvents}
                    disabled={isPushingEvents}
                  >
                    {isPushingEvents ? (
                      <span className="flex items-center gap-2">
                        <Loader2 size={14} className="animate-spin" />
                        Synchronisiere...
                      </span>
                    ) : (
                      <span className="flex items-center gap-2">
                        <Upload size={14} />
                        Events synchronisieren
                      </span>
                    )}
                  </Button>
                )}
              </div>
            )}
          </div>

          {/* ---- Sperrtermin-Kalender (Blockers) ---- */}
          <div className="space-y-3">
            <Label className="text-xs font-semibold text-muted-foreground uppercase tracking-wider">
              Sperrtermin-Kalender
            </Label>

            {hasBlockerCalendar ? (
              <div className="flex items-center gap-2 rounded-md border border-amber-600/30 bg-amber-950/10 px-3 py-2.5">
                <Check size={16} className="text-amber-400 shrink-0" />
                <span className="text-sm font-medium text-foreground">
                  {settings.caldav_blocker_calendar_name}
                </span>
              </div>
            ) : (
              <p className="text-xs text-muted-foreground">
                Noch kein Sperrtermin-Kalender ausgewählt. Wähle einen iCloud-Kalender für
                Sperrtermine.
              </p>
            )}

            {/* Blocker calendar picker */}
            {showBlockerPicker && calendars && calendars.length > 0 ? (
              <div className="space-y-2">
                <div className="space-y-1.5">
                  {calendars.map((cal) => (
                    <label
                      key={cal.href}
                      className="flex items-center gap-2.5 rounded-md border border-border px-3 py-2 cursor-pointer hover:bg-secondary transition-colors"
                    >
                      <input
                        type="radio"
                        name="caldav-blocker-calendar"
                        value={cal.href}
                        checked={selectedBlockerCalendar === cal.href}
                        onChange={() => setSelectedBlockerCalendar(cal.href)}
                        className="shrink-0"
                        style={{ accentColor: 'hsl(var(--primary))' }}
                      />
                      {cal.color && (
                        <span
                          className="w-3 h-3 rounded-full shrink-0"
                          style={{ backgroundColor: safeCalendarColor(cal.color) }}
                        />
                      )}
                      <span className="text-sm text-foreground">{cal.displayName}</span>
                    </label>
                  ))}
                </div>
                <div className="flex gap-2">
                  <Button
                    onClick={handleConnectBlockerCalendar}
                    disabled={!selectedBlockerCalendar || isConnectingBlocker}
                    className="flex-1 bg-primary text-primary-foreground hover:bg-primary/90 font-semibold disabled:opacity-40"
                  >
                    {isConnectingBlocker ? (
                      <span className="flex items-center gap-2">
                        <Loader2 size={15} className="animate-spin" />
                        Verbinde...
                      </span>
                    ) : (
                      'Sperrtermin-Kalender verbinden'
                    )}
                  </Button>
                  <Button
                    variant="outline"
                    disabled={isConnectingBlocker}
                    onClick={() => {
                      setShowBlockerPicker(false);
                      setCalendars(null);
                    }}
                  >
                    Abbrechen
                  </Button>
                </div>
              </div>
            ) : (
              <div className="flex gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  onClick={handleLoadBlockerCalendars}
                  disabled={isTestingEventCal || isTestingBlockerCal}
                >
                  {isTestingBlockerCal && showBlockerPicker ? (
                    <span className="flex items-center gap-2">
                      <Loader2 size={14} className="animate-spin" />
                      Lade...
                    </span>
                  ) : hasBlockerCalendar ? (
                    'Kalender wechseln'
                  ) : (
                    'Kalender auswählen'
                  )}
                </Button>

                {hasBlockerCalendar && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={handlePushBlockers}
                    disabled={isPushingBlockers}
                  >
                    {isPushingBlockers ? (
                      <span className="flex items-center gap-2">
                        <Loader2 size={14} className="animate-spin" />
                        Synchronisiere...
                      </span>
                    ) : (
                      <span className="flex items-center gap-2">
                        <Upload size={14} />
                        Sperrtermine synchronisieren
                      </span>
                    )}
                  </Button>
                )}
              </div>
            )}
          </div>

          {/* ---- Meta info ---- */}
          {lastTestDisplay && (
            <p className="text-xs text-muted-foreground">
              Letzter erfolgreicher Test: {lastTestDisplay}
            </p>
          )}

          {/* ---- Disconnect button ---- */}
          <Button
            variant="outline"
            onClick={() => setDisconnectOpen(true)}
            disabled={isTestingConnection}
            className="w-full border-red-600/30 text-red-400 hover:bg-red-600/10 hover:text-red-400 dark:hover:text-red-400"
          >
            <Unplug size={15} className="mr-2" />
            Verbindung trennen
          </Button>
        </div>
      ) : (
        /* ================================================================ */
        /* NOT CONNECTED STATE                                              */
        /* ================================================================ */
        <div className="max-w-sm space-y-4">
          {needsConfirm && visibleOrigin && <ServerConfirmBox servers={[visibleOrigin]} />}
          {unreadableAddress && (
            <p className="text-xs text-amber-700 dark:text-amber-300">
              Die gespeicherte Adresse ist nicht lesbar. Bitte trage die Adresse neu ein.
            </p>
          )}
          {server.session_only && <SessionOnlyNote />}

          {/* CalDAV URL */}
          <SettingsField
            label="CalDAV-URL"
            settingsKey="caldav_url"
            value={caldavUrl}
            placeholder="https://caldav.icloud.com"
            readOnly={isTestingConnection}
            save={(value) => saveLoginField('caldav_url', value)}
            onValueChange={(value) => {
              setTypedUrl(value);
              dirtyRef.current.url = true;
              setCaldavUrl(value);
              // Die geladene Liste gehört zum bisherigen Konto.
              setCalendars(null);
            }}
          />

          {/* Username */}
          <SettingsField
            label="Benutzername (Apple-ID E-Mail)"
            settingsKey="caldav_username"
            value={username}
            placeholder="name@icloud.com"
            readOnly={isTestingConnection}
            save={(value) => saveLoginField('caldav_username', value)}
            onValueChange={(value) => {
              dirtyRef.current.username = true;
              setUsername(value);
              // Die geladene Liste gehört zum bisherigen Konto.
              setCalendars(null);
            }}
          />

          {/* App-specific password */}
          <div className="space-y-1.5">
            <SettingsField
              label="App-Passwort"
              settingsKey="caldav_password"
              readOnly={isTestingConnection}
              value={password}
              type="password"
              placeholder="xxxx-xxxx-xxxx-xxxx"
              onValueChange={setPassword}
              revealKey="caldav_password"
              state={settings.caldav_password_state}
            />
            <button
              type="button"
              onClick={() => openUrl('https://support.apple.com/de-de/102654')}
              className="text-xs text-primary hover:underline flex items-center gap-1"
            >
              So erstellst du ein App-spezifisches Passwort
              <ExternalLink size={10} />
            </button>
          </div>

          {/* Test button */}
          <Button
            onClick={handleTest}
            disabled={!canTest || isTestingEventCal}
            className="w-full bg-primary text-primary-foreground hover:bg-primary/90 font-semibold disabled:opacity-40 disabled:cursor-not-allowed"
          >
            {isTestingEventCal ? (
              <span className="flex items-center gap-2">
                <Loader2 size={15} className="animate-spin" />
                Verbinde...
              </span>
            ) : needsConfirm ? (
              'Server bestätigen und Verbindung testen'
            ) : (
              'Verbindung testen'
            )}
          </Button>

          {/* Hint when button is disabled */}
          {!canTest &&
            (settings.caldav_password_state === 'unreadable' && password.trim() === '' ? (
              <p className="text-xs text-muted-foreground">
                Das gespeicherte App-Passwort ist auf diesem Rechner nicht lesbar. Bitte neu
                eingeben, um die Verbindung zu testen.
              </p>
            ) : (
              <p className="text-xs text-muted-foreground">
                Alle Felder (URL, Benutzername, App-Passwort) müssen ausgefüllt sein.
              </p>
            ))}

          {/* Calendar list after successful test */}
          {calendars && calendars.length > 0 && (
            <div className="space-y-3 pt-2">
              <Label className="text-sm font-medium text-foreground">
                Bandkalender auswählen ({calendars.length} gefunden)
              </Label>
              <div className="space-y-1.5">
                {calendars.map((cal) => (
                  <label
                    key={cal.href}
                    className="flex items-center gap-2.5 rounded-md border border-border px-3 py-2 cursor-pointer hover:bg-secondary transition-colors"
                  >
                    <input
                      type="radio"
                      name="caldav-calendar"
                      value={cal.href}
                      checked={selectedCalendar === cal.href}
                      onChange={() => setSelectedCalendar(cal.href)}
                      className="shrink-0"
                      style={{ accentColor: 'hsl(var(--primary))' }}
                    />
                    {cal.color && (
                      <span
                        className="w-3 h-3 rounded-full shrink-0"
                        style={{ backgroundColor: safeCalendarColor(cal.color) }}
                      />
                    )}
                    <span className="text-sm text-foreground">{cal.displayName}</span>
                  </label>
                ))}
              </div>
              <Button
                onClick={handleConnect}
                disabled={!selectedCalendar || isConnecting}
                className="w-full bg-primary text-primary-foreground hover:bg-primary/90 font-semibold disabled:opacity-40"
              >
                {isConnecting ? (
                  <span className="flex items-center gap-2">
                    <Loader2 size={15} className="animate-spin" />
                    Verbinde...
                  </span>
                ) : (
                  'Bandkalender verbinden'
                )}
              </Button>
            </div>
          )}

          {calendars && calendars.length === 0 && (
            <p className="text-xs text-amber-400">
              Keine Kalender mit Termin-Unterstützung gefunden. Bitte prüfe die Zugangsdaten.
            </p>
          )}
        </div>
      )}

      {/* ================================================================ */}
      {/* Disconnect Confirmation AlertDialog                               */}
      {/* ================================================================ */}
      <AlertDialog.Root
        open={disconnectOpen}
        onOpenChange={(open) => {
          // Während des Trennens bleibt der Dialog offen (auch bei Escape).
          if (!isDisconnecting) setDisconnectOpen(open);
        }}
      >
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[70] bg-black/50" />
          <AlertDialog.Content
            className="fixed left-1/2 top-1/2 z-[70] -translate-x-1/2 -translate-y-1/2 w-[420px] max-w-[95vw] rounded-lg border border-border bg-card p-6 shadow-xl"
            aria-describedby="disconnect-caldav-description"
          >
            <AlertDialog.Title className="text-base font-semibold mb-1">
              iCloud-Kalender trennen
            </AlertDialog.Title>
            <AlertDialog.Description
              id="disconnect-caldav-description"
              className="text-sm text-muted-foreground mt-2"
            >
              Die gespeicherten Zugangsdaten und der lokale Termin-Cache werden gelöscht. BandCal
              entfernt dabei seine Sperrtermine aus dem iCloud-Kalender. Bereits weitergeleitete
              Termine bleiben erhalten. Beide Kalender (Bandkalender und Sperrtermin-Kalender)
              werden getrennt.
            </AlertDialog.Description>

            <div className="mt-5 flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  disabled={isDisconnecting}
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors disabled:opacity-50"
                >
                  Abbrechen
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={(e) => {
                    // Radix schließt sonst sofort. Das Trennen löscht die Sperrtermine
                    // einzeln in iCloud und kann dauern; nach einem Fehler bleibt der
                    // Dialog für einen neuen Versuch offen.
                    e.preventDefault();
                    void handleDisconnect();
                  }}
                  disabled={isDisconnecting}
                  className="px-4 py-2 rounded-md bg-red-600 text-white text-sm font-medium hover:bg-red-700 transition-colors flex items-center gap-2 disabled:opacity-50"
                >
                  {isDisconnecting && <Loader2 size={14} className="animate-spin" />}
                  {isDisconnecting ? 'Wird getrennt...' : 'Trennen'}
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </section>
  );
}

import { invoke } from '@tauri-apps/api/core';

/**
 * Allow-list of setting keys accepted by the Rust `update_setting` command.
 * Mirrors the match-arms in `bandcal/src-tauri/src/commands/settings.rs::update_setting`
 * so a typo in any caller fails at TypeScript-compile-time instead of as a
 * silent runtime no-op.
 *
 * Includes `smtp_password` / `caldav_password` even though they are not part
 * of the renderer-facing `Settings` payload (M-15): they are write-only from
 * the UI's point of view but the backend still accepts updates for them.
 */
export type SettingKey =
  | 'theme'
  | 'organizer_name'
  | 'organizer_email'
  | 'band_name'
  | 'band_logo'
  | 'smtp_host'
  | 'smtp_port'
  | 'smtp_user'
  | 'smtp_password'
  | 'smtp_encryption'
  | 'smtp_last_test_at'
  | 'smtp_last_test_ok'
  | 'sidebar_collapsed'
  | 'caldav_url'
  | 'caldav_username'
  | 'caldav_password'
  | 'caldav_last_test_at'
  | 'caldav_last_test_ok'
  | 'caldav_connected'
  | 'enabled_event_types'
  | 'auto_send_mail_on_sync';

/**
 * D-10: tri-state for stored secrets. `'unset'` — nothing stored. `'set'` —
 * a value is stored and decryptable on this machine. `'unreadable'` — a
 * value is stored (`enc:v1:…` in the DB) but cannot be decrypted on this
 * Windows account/machine (e.g. a shared NAS database written by another
 * band member). An `'unreadable'` value is NEVER auto-overwritten or
 * cleared by the UI — only a deliberate re-entry by the user replaces it.
 */
export type PasswordState = 'unset' | 'set' | 'unreadable';

/** D-25: `unset` = keine Verbindung bzw. kein Host. */
export type ServerState = 'unset' | 'confirmed' | 'unconfirmed';

/** Bestätigter CalDAV-Server; `entered`/`home` sind Origins ohne Benutzer und Pfad. */
export interface CaldavServerStatus {
  state: ServerState;
  entered: string | null;
  home: string | null;
  entered_confirmed: boolean;
  /** Die Bestätigung ließ sich nicht speichern und gilt nur bis zum Beenden. */
  session_only: boolean;
}

export interface SmtpServerStatus {
  state: ServerState;
  host: string;
  port: number;
  encryption: string;
  host_valid: boolean;
  session_only: boolean;
}

export type SmtpEncryption = 'SSL' | 'STARTTLS' | 'NONE';
/** Was der Nutzer gerade geändert hat; entscheidet im Backend über die Bestätigung. */
export type SmtpChange = 'host' | 'preset' | 'port' | 'encryption';

export interface Settings {
  id: number;
  theme: string;
  timezone: string;
  organizer_name: string;
  organizer_email: string;
  band_name: string;
  smtp_host: string;
  smtp_port: number;
  smtp_user: string;
  /** M-15/D-10: tri-state of the stored SMTP password (plaintext is never sent; use revealPassword). */
  smtp_password_state: PasswordState;
  smtp_encryption: string;
  smtp_last_test_at: string | null;
  smtp_last_test_ok: number;
  sidebar_collapsed: number;
  // CalDAV / iCloud fields
  caldav_url: string;
  caldav_username: string;
  /** M-15/D-10: tri-state of the stored CalDAV password (plaintext is never sent; use revealPassword). */
  caldav_password_state: PasswordState;
  caldav_calendar_path: string;
  caldav_calendar_name: string;
  caldav_server_url: string;
  caldav_principal_path: string;
  caldav_blocker_calendar_path: string;
  caldav_blocker_calendar_name: string;
  caldav_last_test_at: string | null;
  caldav_last_test_ok: number;
  caldav_connected: number;
  band_logo: string;
  enabled_event_types: string;
  auto_send_mail_on_sync: number;
  caldav_server: CaldavServerStatus;
  smtp_server: SmtpServerStatus;
}

export interface Member {
  id: number;
  name: string;
  email: string;
  role: 'Manager' | 'Musiker' | 'Crew';
  instrument: string | null;
  tags: string | null; // JSON string '["tag1","tag2"]'
  active: number; // 0 | 1
  created_at: string;
  updated_at: string;
}

export interface MemberFeed {
  id: number;
  member_id: number;
  url: string;
  label: string;
  enabled: number; // 0 | 1
  last_synced_at: string | null;
  event_count: number | null;
  last_error: string | null;
  filter_mode: 'all_day' | 'all';
  /**
   * AVL-08: Anzahl noch wirksamer Sperrtermine, die beim letzten Sync eines
   * roh leeren Feeds stehen blieben. NULL = kein Hinweis; vom Backend gesetzt,
   * vom naechsten nicht-leeren Sync zurueckgesetzt (Tauri liefert snake_case).
   */
  empty_kept_blockers: number | null;
}

export interface Blocker {
  id: number;
  member_id: number;
  start_at: string;
  end_at: string;
  title: string;
  note: string | null;
  manager_notes: string | null;
  all_day: number; // 0 | 1
  feed_uid: string | null;
  source: 'manual' | 'feed';
  recurrence_group_id: string | null;
  created_at: string;
  deletable: number; // 0 | 1 — Backend-berechnet (03-06): manuell ODER Legacy-Feed ohne Herkunft; Lösch-Gate der UI
}

/** D-09: vollständige Zeile der Tabelle `blockers`, wie `delete_blocker` sie liefert und
 *  `restore_blockers` sie wieder anlegt (snake_case wie die Spalten). */
export interface BlockerRow {
  id: number;
  member_id: number;
  start_at: string;
  end_at: string;
  title: string;
  note: string | null;
  all_day: number; // 0 | 1
  feed_uid: string | null;
  source: string;
  created_at: string;
  recurrence_group_id: string | null;
  manager_notes: string | null;
  feed_id: number | null;
  last_seen_sync: string | null;
}

/** Ergebnis von `restore_blockers`: Zeilen gelöschter Mitglieder werden übersprungen. */
export interface RestoreBlockersOutcome {
  restored: number;
  /** Jede id einmal, aufsteigend. */
  skippedMemberIds: number[];
}

/** BLOCK-08: Rückgabe von `create_blocker` -- signalisiert die 365-Instanz-Kappung
 *  statt sie still zu verwerfen (Plan 03-06). */
export interface CreateBlockerResult {
  totalInserted: number;
  truncated: boolean;
}

/** D-03/BLOCK-05: Umfangs-Vorschau vor der Serien-Löschbestätigung (Plan 03-06). */
export interface BlockerSeriesScope {
  thisMemberCount: number;
  totalCount: number;
  memberCount: number;
}

export interface SyncProgress {
  done: number;
  total: number;
  memberName: string;
  success: boolean;
  error: string | null;
}

export interface SyncResult {
  succeeded: number;
  failed: { memberName: string; error: string }[];
  skippedNoFeed: number;
  cancelled?: boolean; // Backend-Feld aus Plan 02-01 (sync_all_feeds_inner)
  // D-06/FEED-02: nicht-fatale Warnungen (RRULE-Skip, 365-Cap), Plan 03-05
  feedWarnings: string[];
}

export interface FeedValidationResult {
  url: string;
  event_count: number;
  converted: boolean;
}

export function parseTags(tags: string | null): string[] {
  if (!tags) return [];
  try {
    const parsed: unknown = JSON.parse(tags);
    return Array.isArray(parsed) ? (parsed as string[]) : [];
  } catch {
    return [];
  }
}

export type EventType = 'Gig' | 'Probe' | 'Meeting' | 'Sonstiges';
export type EventStatus = 'TENTATIVE' | 'NEGOTIATING' | 'CONFIRMED' | 'CANCELLED';

export const EVENT_TYPE_COLORS: Record<EventType, string> = {
  Gig: '#8B5CF6',
  Probe: '#10B981',
  Meeting: '#F59E0B',
  Sonstiges: '#6B7280',
};

export const STATUS_COLORS: Record<EventStatus, string> = {
  TENTATIVE: '#16A34A', // green-600 -- "Option" = frei/moeglich
  NEGOTIATING: '#CA8A04', // yellow-600 -- "Vertrag" = in Arbeit
  CONFIRMED: '#DC2626', // red-600 -- "Bestaetigt" = belegt/gesperrt
  CANCELLED: '#171717', // neutral-900 -- "Abgesagt" = tot/erledigt
};

/** Dark mode override for CANCELLED -- black is invisible on dark backgrounds */
export const STATUS_COLORS_DARK: Partial<Record<EventStatus, string>> = {
  CANCELLED: '#E5E5E5', // neutral-200
};

export const STATUS_LABELS: Record<EventStatus, string> = {
  TENTATIVE: 'Option',
  NEGOTIATING: 'Vertrag',
  CONFIRMED: 'Bestätigt',
  CANCELLED: 'Abgesagt',
};

export const STATUS_DESCRIPTIONS: Record<EventStatus, string> = {
  TENTATIVE: 'Termin ist eine Option \u2013 noch nicht festgelegt',
  NEGOTIATING: 'Vertrag in Arbeit',
  CONFIRMED: 'Termin ist best\u00e4tigt und belegt',
  CANCELLED: 'Termin wurde abgesagt',
};

/** Return the correct status color, respecting dark mode for CANCELLED. */
export function getStatusColor(status: EventStatus, isDark: boolean): string {
  const darkOverride = STATUS_COLORS_DARK[status];
  if (isDark && darkOverride) {
    return darkOverride;
  }
  return STATUS_COLORS[status];
}

/** Schriftklasse auf der Statusfarbe (mindestens 4,5:1, D-10). */
export function getStatusTextClass(status: EventStatus, isDark: boolean): string {
  if (status === 'CANCELLED') return isDark ? 'text-black' : 'text-white';
  if (status === 'CONFIRMED') return 'text-white';
  return 'text-[#0a0a0a]';
}

/** Return the statuses available for transition based on event type and current status.
 *  - CANCELLED is final: returns empty array (no transitions out).
 *  - NEGOTIATING (Vertrag) only available for Gig and Sonstiges.
 *  - Current status is excluded (can't transition to self).
 *
 *  INFO-004 / L-2: backwards transitions are intentional. The manager can
 *  walk a Gig from CONFIRMED back down to TENTATIVE if a booking falls
 *  through but the slot stays open — only CANCELLED is a one-way trip.
 *  Treat this as the team-validated state machine, not an oversight.
 */
export function getAvailableStatuses(
  eventType: EventType,
  currentStatus: EventStatus,
): EventStatus[] {
  if (currentStatus === 'CANCELLED') return [];

  const all: EventStatus[] = ['TENTATIVE', 'NEGOTIATING', 'CONFIRMED', 'CANCELLED'];
  let statuses = all.filter((s) => s !== currentStatus);

  if (eventType !== 'Gig' && eventType !== 'Sonstiges') {
    statuses = statuses.filter((s) => s !== 'NEGOTIATING');
  }

  return statuses;
}

export const EVENT_TYPE_LABELS: Record<EventType, string> = {
  Gig: 'Gig',
  Probe: 'Probe',
  Meeting: 'Meeting',
  Sonstiges: 'Sonstiges',
};

export interface BandEvent {
  id: number;
  uid: string;
  title: string;
  start_at: string;
  end_at: string;
  location: string | null;
  description: string | null;
  manager_notes: string | null;
  all_day: number;
  event_type: EventType;
  status: EventStatus;
  sequence: number;
  created_at: string;
  updated_at: string;
}

// ---------------------------------------------------------------------------
// Mail / send interfaces
// ---------------------------------------------------------------------------

export interface ConflictMember {
  id: number;
  name: string;
}

export interface RecipientStatus {
  member_id: number;
  member_name: string;
  status: string; // 'sent' | 'failed' | 'ausstehend'
  sent_at: string | null;
  error: string | null;
}

/** Ergebnis von `create_event`. */
export interface CreateEventOutcome {
  id: number;
  /** D-38: inzwischen gelöschte Teilnehmer, die nicht übernommen wurden. */
  skippedMemberIds: number[];
}

/**
 * Ergebnis von `update_event` (D-14). Bei `conflict` und `gone` wurde nichts geschrieben.
 */
export type UpdateEventOutcome =
  | { kind: 'saved'; sequence: number; skippedMemberIds: number[] }
  | { kind: 'conflict'; sequence: number; status: EventStatus }
  | { kind: 'gone' };

export interface EventSendStatus {
  last_sent_at: string | null;
  /**
   * Seit G-09-1: "der Termin schuldet noch eine Mail". Nicht abgesagte Termine: New ∪
   * Updated-Selektor des Sync ohne Zeit- und Typfilter (D-23); abgesagte Termine: offene
   * Absage (D-21). Auch bei nie versendeten Terminen true; Verbraucher koppeln an
   * `has_sent_request`, wenn sie "erneut" meinen.
   */
  has_pending_update: boolean;
  recipients: RecipientStatus[];
  method: string | null; // 'REQUEST' | 'CANCEL' | null
  /**
   * true = für den Termin existiert eine Einladung (REQUEST), die gesendet wurde oder
   * möglicherweise angekommen ist (Sende-Zeitlimit, D-22), an IRGENDEIN Mitglied, auch an
   * später entfernte oder deaktivierte. Spiegelt die
   * Bedingung der Absage-Wege (Sync-Nachholweg, Direktversand); `recipients` zeigt
   * dagegen nur aktuelle aktive Zugewiesene mit ihrer letzten Zeile.
   */
  has_sent_request: boolean;
  /**
   * Seit G-09-1 (D-24): true = ein aktuell zugeordnetes, aktives Nicht-Manager-Mitglied hält einen
   * gesendeten REQUEST zum aktuellen Stand (sequence_sent >= Termin-Sequenz); bei abgesagten Terminen immer false.
   */
  has_current_recipient: boolean;
  /**
   * Seit IN-03 (09-REVIEW): true = ein aktuell zugeordnetes, aktives Nicht-Manager-Mitglied hat den
   * aktuellen Stand noch nicht (kein gesendeter REQUEST mit sequence_sent >= Termin-Sequenz); bei
   * abgesagten Terminen immer false. has_pending_update && !has_pending_member = nur noch die
   * Absage an ausgetragene Mitglieder ist offen.
   */
  has_pending_member: boolean;
}

// snake_case mirrors serde in commands/mail.rs (kein rename_all)
export interface SendProgress {
  /** MAIL-10: Event, zu dem dieser Fortschritt gehört (globaler Event-Bus). */
  event_id: number;
  current: number;
  total: number;
  member_name: string;
  success: boolean;
}

export interface SendResult {
  succeeded: number;
  failed: number;
  /** MAIL-06: Empfänger, die den aktuellen Stand schon hatten (serde default 0). */
  skipped: number;
  /** D-39: true heißt, nichts ging raus: Der Termin hat sich seit der Anzeige geändert. */
  stale?: boolean;
  errors: string[];
}

// ---------------------------------------------------------------------------
// Conflict / Dashboard interfaces
// ---------------------------------------------------------------------------

export interface ConflictInfo {
  memberId: number;
  memberName: string;
  blockerTitle: string;
}

export interface DashboardStats {
  total: number;
  options: number;
  negotiating: number;
  confirmed: number;
  cancelled: number;
}

export interface ResetCounts {
  members: number;
  events: number;
  blockers: number;
  feeds: number;
  icloudEvents: number;
  icloudEventForwards: number;
  eventSendLog: number;
}

/**
 * CR-01/D-16/D-20a: mirrors `commands::settings::FactoryResetError` (camelCase
 * serde). `poolClosed === true` means `state.db.close()` already ran on the
 * backend -- the app must not keep running, the frontend has to force a
 * restart. `poolClosed === false` means a clean abort BEFORE the pool was
 * closed -- nothing happened, no restart is required.
 */
export interface FactoryResetError {
  message: string;
  poolClosed: boolean;
}

/** Type guard for the rejection value of `api.factoryReset` -- distinguishes
 *  the structured `FactoryResetError` from any other shape a rejected
 *  promise might carry. */
export function isFactoryResetError(err: unknown): err is FactoryResetError {
  return (
    typeof err === 'object' &&
    err !== null &&
    typeof (err as FactoryResetError).message === 'string' &&
    typeof (err as FactoryResetError).poolClosed === 'boolean'
  );
}

/** SEC-09/D-18: mirrors `commands::settings::ResetFiles`. */
export interface ResetFiles {
  /** Eigene Datenbank, die gerade in Benutzung ist. */
  customDbPath: string | null;
  /** Namen der Sicherungen daneben, die das Häkchen mitlöscht. */
  files: string[];
  /** Die eigene Datenbank liegt im App-Datenordner und wird in jedem Fall gelöscht. */
  customDbInDataDir: boolean;
  /** Ausweichmodus (D-21): die konfigurierte, gerade unbenutzte Datenbank. */
  fallbackDbPath: string | null;
  /** CR-B1: unbenutzte Datenbank am Standardort, verschwindet in jedem Fall. */
  previousDbPath: string | null;
  /** CR-B1: automatische Sicherungen im App-Datenordner. */
  dataDirBackups: string[];
}

/** SEC-09: mirrors `commands::settings::FactoryResetReport`. */
export interface FactoryResetReport {
  /** Was sich nicht löschen ließ; der Dialog nennt es vor dem Neustart. */
  notDeleted: string[];
}

/**
 * PERS-10/D-23/D-25: a single automatic import backup.
 * `createdAt` is a UTC ISO string (`Z` suffix) -- use `new Date(createdAt)`,
 * never slice/parse the string manually.
 */
export interface BackupEntry {
  path: string;
  createdAt: string;
  sizeBytes: number;
}

/**
 * D-23: `directory`/`dbIsCustom` travel alongside `entries` in the same
 * response so the "why do backups live here, not next to my custom DB"
 * explanation can never drift out of sync with the list itself.
 */
export interface BackupList {
  directory: string;
  dbIsCustom: boolean;
  entries: BackupEntry[];
}

/** D-01/D-05: startup fallback/credential state surfaced by `get_startup_status`. */
export interface StartupStatus {
  fallbackActive: boolean;
  requestedPath: string | null;
  credentialsUnreadable: boolean;
  /** WR-02: reason for the fallback, mirrors `db::FallbackReason` (serde `lowercase`). */
  fallbackReason: 'unreachable' | 'database' | null;
}

/**
 * D-22: mirrors `commands::settings::DbPathInfo` (camelCase serde). The
 * network flag comes from the backend (`GetDriveTypeW`/UNC via
 * `is_network_path`), applied to the same parent directory the journal-mode
 * decision in `db.rs` already uses -- the frontend must not re-derive this
 * via a string heuristic (mapped drive letters like `Z:\...` would never
 * match one).
 */
export interface DbPathInfo {
  path: string;
  isNetwork: boolean;
  isCustom: boolean;
}

export interface EventConflict {
  eventId: number;
  memberId: number;
  memberName: string;
  blockerTitle: string;
}

// ---------------------------------------------------------------------------
// CalDAV / iCloud interfaces
// ---------------------------------------------------------------------------

export interface ICloudEvent {
  id: number;
  uid: string;
  etag: string | null;
  href: string | null;
  title: string;
  startAt: string;
  endAt: string;
  location: string | null;
  description: string | null;
  allDay: number;
  rawIcs: string | null;
  lastSyncedAt: string;
  createdAt: string;
  forwardedEventId: number | null;
}

/** D-25: was iCloud zeigte, roh. Das Backend vergleicht es vor dem Anlegen Feld für Feld. */
export type ICloudSource = Pick<
  ICloudEvent,
  'title' | 'startAt' | 'endAt' | 'location' | 'description' | 'allDay'
>;

/** Reine Auswahl ohne Umwandlung: `null` bleibt `null`, `allDay` bleibt 0 oder 1. */
export function toIcloudSource({
  title,
  startAt,
  endAt,
  location,
  description,
  allDay,
}: ICloudEvent): ICloudSource {
  return { title, startAt, endAt, location, description, allDay };
}

/** Gegenstück zu `CreateFromIcloudOutcome` in `commands/caldav.rs`. */
export type CreateFromIcloudOutcome =
  | { kind: 'created'; id: number; skippedMemberIds: number[] }
  | { kind: 'sourceChanged'; current: ICloudSource }
  | { kind: 'sourceGone' };

export interface CalendarInfo {
  href: string;
  displayName: string;
  supportsVevent: boolean;
  color: string | null;
  ctag: string | null;
}

export interface SelectCalendarResponse {
  ok: boolean;
  syncWarning: string | null;
  /** D-31: offene Löschungen, deren Kopie im bisherigen Kalender bleibt. */
  remainingEventCopies: number;
}

export interface ConnectionTestResult {
  calendars: CalendarInfo[];
  /** D-33: nach einem Kontowechsel im alten Konto verbliebene Kopien, sonst 0. */
  remainingEventCopies: number;
}

/** Eigene Sperrtermine im bisherigen Kalender: gelöscht bzw. stehen geblieben. */
export interface BlockerCleanupResult {
  removed: number;
  remaining: number;
}

/** Trennen: dazu die offenen Löschungen, deren Kopie in iCloud bleibt (D-31). */
export interface DisconnectResult extends BlockerCleanupResult {
  remainingEventCopies: number;
}

export interface ICloudChangeInfo {
  icloudEventId: number;
  bandcalEventId: number;
  changeType: 'modified' | 'deleted';
  changedFields: string[];
}

/** D-32: Termine aus einem anderen iCloud-Konto, über die noch nicht entschieden ist. */
export interface IcloudTransferQuestion {
  account: string;
  count: number;
}

export interface PushCaldavResult {
  pushed: number;
  deleted: number;
  errors: string[];
  cancelled?: boolean; // D-14 (Phase 14): true if aborted by user
  /** D-01: Nenner der Push-Schleife (Anzahl zu pushender Eintraege), nur gesetzt,
   *  wenn der Lauf innerhalb der Item-Schleife abgebrochen wurde. */
  total?: number | null;
}

/** Phasen-Progress-Event von `full_sync` (D-01/D-02). Eigenstaendiges Event
 *  `full_sync_progress`, NICHT dasselbe Schema wie `sync_progress`. */
export interface FullSyncProgress {
  phase: 'feeds' | 'icloud' | 'emails';
  label: string;
  done?: number | null;
  total?: number | null;
}

/** Aggregiertes Ergebnis von `full_sync` (SYNC-01, D-13: ersetzt den
 *  vormaligen kombinierten Sync-und-Mail-Result-Typ ersatzlos). Camelcase-
 *  Spiegel von `commands::sync::FullSyncResult`. */
export interface FullSyncResult {
  // --- Phase 1: Feeds ---
  feedsSucceeded: number;
  feedsFailed: { memberName: string; error: string }[];
  feedsSkippedNoFeed: number;
  // D-06/FEED-02: nicht-fatale Feed-Warnungen (RRULE-Skip, 365-Cap), Plan 03-05
  feedWarnings: string[];

  // --- Phase 2: iCloud (Import + Apply + Event-Push + Blocker-Push + Blocker-Pull) ---
  icloudSynced: number;
  icloudDeleted: number;
  eventsPushed: number;
  blockersPushed: number;
  /** D-01: Nenner fuer "X von Y Terminen gepusht" -- nur nicht-null fuer den Schritt,
   *  der INNERHALB seiner Item-Schleife abgebrochen wurde. Spiegelt den serde-
   *  camelCase-Schluessel von sync.rs (gepinnt durch
   *  d01_full_sync_result_camel_case_totals). */
  eventsPushTotal: number | null;
  /** D-01/D-10: analog zu eventsPushTotal; zaehlt zusammengefasste Segmente. */
  blockersPushTotal: number | null;
  blockersPulled: number;
  icloudErrors: string[];
  icloudSyncWarning?: string | null;
  // CAL-08: nicht-fatale Blocker-Pull-Warnungen, Plan 03-04/03-05
  icloudWarnings: string[];
  /** W-2: automatisch abgesagte Termine (Titel und Datum). */
  icloudAutoCancelled: string[];
  /** W-2: im Abruf fehlende, aber nicht abgesagte Termine samt Grund. */
  icloudCancelSkipped: string[];

  /** B6-Pflichtfeld: nicht-fatale Per-Event-CalDAV-Fehler + Mail-Erkennungs-
   *  Query-Fehler. Ohne dieses Feld waere D-12 ("zero errors of any kind")
   *  aus dem Result nicht berechenbar. */
  syncErrors: string[];

  // --- Phase 3: E-Mails (nur befuellt wenn notify=true) ---
  newEmailsSent: number;
  updateEmailsSent: number;
  cancelEmailsSent: number;
  emailErrors: string[];

  /** D-10: gesetzt, wenn iCloud-Import oder Settings-Laden fatal fehlschlug --
   *  die Mail-Phase wurde dann NICHT ausgefuehrt, die bis dahin gesammelten
   *  Feed-/iCloud-Zaehler bleiben trotzdem sichtbar. */
  fatalError?: string | null;

  /** true, wenn full_sync per User-Abbruch vorzeitig zurueckkehrte. */
  cancelled: boolean;

  /** D-12 woertlich: true genau dann, wenn der Lauf komplett fehlerfrei und
   *  nicht abgebrochen durchlief (inkl. syncErrors, B6). Einzige Quelle fuer
   *  "Letzter Sync"-Gating (SYNC-07). */
  success: boolean;
}

/** D-44: `deleted` = Original wird gelöscht, `kept` = es bleibt, `none` = keines betroffen. */
export type IcloudOriginalFate = 'none' | 'deleted' | 'kept';

export const api = {
  getSettings: () => invoke<Settings>('get_settings'),
  /** M-15: fetch a single stored secret on demand (eye-click), e.g. 'smtp_password'. */
  revealPassword: (field: string) => invoke<string>('reveal_password', { field }),
  /** D-33: liefert nach einem Kontowechsel die Zahl der verbliebenen Termin-Kopien, sonst 0. */
  updateSetting: (key: SettingKey, value: string) =>
    invoke<number>('update_setting', { key, value }),
  sendTestEmail: (recipient: string) => invoke<string>('send_test_email', { recipient }),
  getResetCounts: () => invoke<ResetCounts>('get_reset_counts'),
  getResetFiles: () => invoke<ResetFiles>('get_reset_files'),
  /** D-15/D-18: `deleteCustomDb` ist Default AUS; nur bei `true` werden eine
   *  Custom-DB und die Sicherungen daneben mitgelöscht (Rust-Parameter
   *  `delete_custom_db`, camelCase Tauri-Auto-Konvertierung). Bei Erfolg nennt
   *  das Ergebnis, was sich nicht löschen ließ.
   *  CR-01/D-16/D-20a: lehnt mit einem `FactoryResetError`-Objekt ab (nicht
   *  mehr mit einem rohen String) -- `poolClosed` entscheidet, ob der
   *  Aufrufer einen Neustart erzwingen muss (siehe `isFactoryResetError`). */
  factoryReset: (deleteCustomDb: boolean) =>
    invoke<FactoryResetReport>('factory_reset', { deleteCustomDb }),
  exportDatabase: () => invoke<string>('export_database'),
  importDatabase: () => invoke('import_database'),
  /** D-22: das Netzlaufwerk-Flag kommt aus dem Backend (`GetDriveTypeW`/UNC),
   *  damit das Frontend nicht per String-Heuristik rät. */
  getDbPath: () => invoke<DbPathInfo>('get_db_path'),
  // PERS-06: returns null on success (change applied, app restarts) or a
  // structured conflict { folder } if the target already has a bandcal.sqlite
  // -- the caller must then resolve it via applyDbPathChange(action)
  // instead of re-calling changeDbPath (which would re-open the folder picker).
  // D-13: the backend remembers the chosen folder and uses it once; `folder`
  // in the result is for display only.
  changeDbPath: () => invoke<{ folder: string } | null>('change_db_path'),
  applyDbPathChange: (action: 'adopt' | 'overwrite') =>
    invoke<void>('apply_db_path_change', { action }),
  resetDbPath: () => invoke('reset_db_path'),
  /** PERS-10/D-23/D-25: at most 3 newest automatic import backups, plus
   *  where they live and whether the running DB is at a custom path. */
  listBackups: () => invoke<BackupList>('list_backups'),
  /** D-25: restores the running DB from one of the automatic backups --
   *  goes through the same validation as importDatabase and backs up the
   *  current state first (reversible). `path` must be one of the paths
   *  returned by listBackups. */
  restoreBackup: (path: string) => invoke<void>('restore_backup', { path }),
  /** D-17: der Neustart ist ein eigener Command, damit das Frontend
   *  localStorage erst nach einem erfolgreichen Backend-Call leeren kann
   *  (PERS-11). */
  restartApp: () => invoke<void>('restart_app'),
  getStartupStatus: () => invoke<StartupStatus>('get_startup_status'),
  /** D-14: quittiert das Backend-Einmal-Flag; ohne Quittung erscheint die
   *  Meldung beim naechsten Start erneut. */
  ackCredentialWarning: () => invoke<void>('ack_credential_warning'),
  uploadBandLogo: (data: string) => invoke('upload_band_logo', { data }),
  getBandLogo: () => invoke<string | null>('get_band_logo'),
  removeBandLogo: () => invoke('remove_band_logo'),

  // Member commands
  listMembers: (): Promise<Member[]> => invoke('list_members'),
  createMember: (
    name: string,
    email: string,
    role: string,
    instrument?: string,
    tags?: string,
  ): Promise<number> => invoke('create_member', { name, email, role, instrument, tags }),
  updateMember: (
    id: number,
    name: string,
    email: string,
    role: string,
    instrument?: string,
    tags?: string,
  ): Promise<void> => invoke('update_member', { id, name, email, role, instrument, tags }),
  toggleMemberActive: (id: number, active: boolean): Promise<void> =>
    invoke('toggle_member_active', { id, active }),
  deleteMember: (id: number): Promise<void> => invoke('delete_member', { id }),

  // Feed commands
  // NOTE: Tauri v2 maps camelCase JS keys → snake_case Rust params automatically.
  validateFeed: (url: string): Promise<FeedValidationResult> => invoke('validate_feed', { url }),
  addMemberFeed: (memberId: number, url: string, label: string): Promise<number> =>
    invoke('add_member_feed', { memberId, url, label }),
  listMemberFeeds: (memberId: number): Promise<MemberFeed[]> =>
    invoke('list_member_feeds', { memberId }),
  toggleMemberFeed: (feedId: number, enabled: boolean): Promise<void> =>
    invoke('toggle_member_feed', { feedId, enabled }),
  deleteMemberFeed: (feedId: number): Promise<void> => invoke('delete_member_feed', { feedId }),
  updateMemberFeedFilter: (feedId: number, filterMode: 'all_day' | 'all'): Promise<void> =>
    invoke('update_member_feed_filter', { feedId, filterMode }),

  // Sync commands
  syncSingleMemberFeed: (memberId: number): Promise<SyncResult> =>
    invoke('sync_single_member_feed', { memberId }),
  cancelSync: (): Promise<void> => invoke('cancel_sync'),

  // Blocker commands
  listBlockers: (memberId?: number, includePast?: boolean): Promise<Blocker[]> =>
    invoke('list_blockers', { memberId, includePast }),
  createBlocker: (
    memberIds: number[],
    title: string,
    note: string | null,
    managerNotes: string | null,
    startAt: string,
    endAt: string,
    allDay: boolean,
    recurrencePattern?: 'Weekly' | 'Monthly',
    recurrenceEnd?: { Date: string } | { Count: number },
  ): Promise<CreateBlockerResult> =>
    invoke('create_blocker', {
      memberIds,
      title,
      note,
      managerNotes,
      startAt,
      endAt,
      allDay,
      recurrencePattern,
      recurrenceEnd,
    }),
  updateBlocker: (
    id: number,
    title: string,
    note: string | null,
    managerNotes: string | null,
    startAt: string,
    endAt: string,
    allDay: boolean,
  ): Promise<void> =>
    invoke('update_blocker', { id, title, note, managerNotes, startAt, endAt, allDay }),
  // C1: allMembers ist PFLICHT (kein Default) -- erzwingt an jeder Call-Site
  // die explizite Scope-Wahl aus dem D-03-Dialog; das Rust-Command nimmt
  // Option<bool>, ein vergessenes drittes Argument kompiliert hier nicht.
  deleteBlocker: (id: number, deleteSeries: boolean, allMembers: boolean): Promise<BlockerRow[]> =>
    invoke('delete_blocker', { id, deleteSeries, allMembers }),
  restoreBlockers: (rows: BlockerRow[]): Promise<RestoreBlockersOutcome> =>
    invoke('restore_blockers', { rows }),
  // D-03/BLOCK-05: Umfangs-Vorschau vor der Serien-Löschbestätigung (Plan 03-06).
  getBlockerSeriesScope: (id: number): Promise<BlockerSeriesScope> =>
    invoke('get_blocker_series_scope', { id }),

  // Mail commands
  checkSendConflicts: (eventId: number): Promise<ConflictMember[]> =>
    invoke('check_send_conflicts', { eventId }),
  getEventSendStatus: (eventId: number): Promise<EventSendStatus> =>
    invoke('get_event_send_status', { eventId }),
  getSendStatusesBatch: (eventIds: number[]): Promise<Record<number, EventSendStatus>> =>
    invoke('get_send_statuses_batch', { eventIds }),
  // D-39: `expectedSequence` ist der Stand, den der Nutzer gesehen hat. Ohne ihn (`null`) prüft
  // das Backend nichts (D-40).
  sendEventInvitation: (eventId: number, expectedSequence?: number): Promise<SendResult> =>
    invoke('send_event_invitation', { eventId, expectedSequence: expectedSequence ?? null }),
  sendEventCancel: (eventId: number, cancelReason?: string): Promise<SendResult> =>
    invoke('send_event_cancel', { eventId, cancelReason: cancelReason ?? null }),

  // Conflict / Dashboard commands
  checkConflicts: (startAt: string, endAt: string, memberIds: number[]): Promise<ConflictInfo[]> =>
    invoke('check_conflicts', { startAt, endAt, memberIds }),
  getDashboardStats: (): Promise<DashboardStats> => invoke('get_dashboard_stats'),
  getConflictsForEvents: (eventIds: number[]): Promise<EventConflict[]> =>
    invoke('get_conflicts_for_events', { eventIds }),

  // Event commands
  listEvents: (): Promise<BandEvent[]> => invoke('list_events'),
  createEvent: (
    title: string,
    startAt: string,
    endAt: string,
    location: string | null,
    description: string | null,
    managerNotes: string | null,
    allDay: boolean,
    eventType: string,
    status: string,
    recipientIds: number[],
  ): Promise<CreateEventOutcome> =>
    invoke('create_event', {
      title,
      startAt,
      endAt,
      location,
      description,
      managerNotes,
      allDay,
      eventType,
      status,
      recipientIds,
    }),
  updateEvent: (
    id: number,
    title: string,
    startAt: string,
    endAt: string,
    location: string | null,
    description: string | null,
    managerNotes: string | null,
    allDay: boolean,
    eventType: string,
    status: string,
    recipientIds: number[],
    expectedSequence: number,
  ): Promise<UpdateEventOutcome> =>
    invoke('update_event', {
      id,
      title,
      startAt,
      endAt,
      location,
      description,
      managerNotes,
      allDay,
      eventType,
      status,
      recipientIds,
      expectedSequence,
    }),
  updateEventStatus: (id: number, status: string): Promise<void> =>
    invoke('update_event_status', { id, status }),
  getEventMembers: (eventId: number): Promise<number[]> => invoke('get_event_members', { eventId }),
  getEventMembersBatch: (eventIds: number[]): Promise<Record<number, number[]>> =>
    invoke('get_event_members_batch', { eventIds }),
  deleteEvent: (id: number): Promise<void> => invoke('delete_event', { id }),
  /** D-23, D-44: Was geschieht beim Löschen dieses Termins mit dem Original in iCloud? */
  eventDeleteRemovesIcloudOriginal: (id: number): Promise<IcloudOriginalFate> =>
    invoke('event_delete_removes_icloud_original', { id }),
  /**
   * Cancel-and-delete: flips the event to CANCELLED, sends METHOD:CANCEL
   * mails to all members who previously got a REQUEST, then performs the
   * CalDAV-DELETE for the pushed copy and for the iCloud source, the latter
   * only if it is a single event (a recurring source stays, D-44). The events
   * row stays as CANCELLED for audit trail.
   * Use this whenever event_send_log already has a REQUEST entry.
   */
  cancelAndDeleteEvent: (id: number, reason?: string): Promise<SendResult> =>
    invoke('cancel_and_delete_event', { id, reason: reason ?? null }),

  // CalDAV / iCloud commands
  testCaldavConnection: (
    caldavUrl: string,
    username: string,
    password: string,
    /** D-25: nur aus dem sichtbaren Verbindungsformular. */
    serverConfirmed?: boolean,
  ): Promise<ConnectionTestResult> =>
    invoke('test_caldav_connection', { caldavUrl, username, password, serverConfirmed }),
  confirmCaldavServer: (entered: string, home: string): Promise<void> =>
    invoke('confirm_caldav_server', { entered, home }),
  confirmSmtpServer: (host: string, port: number, encryption: string): Promise<void> =>
    invoke('confirm_smtp_server', { host, port, encryption }),
  saveSmtpServer: (
    host: string,
    port: string,
    encryption: SmtpEncryption,
    changed: SmtpChange,
  ): Promise<void> => invoke('save_smtp_server', { host, port, encryption, changed }),
  selectCaldavCalendar: (
    calendarPath: string,
    calendarName: string,
  ): Promise<SelectCalendarResponse> =>
    invoke('select_caldav_calendar', { calendarPath, calendarName }),
  selectCaldavBlockerCalendar: (
    calendarPath: string,
    calendarName: string,
  ): Promise<BlockerCleanupResult> =>
    invoke('select_caldav_blocker_calendar', { calendarPath, calendarName }),
  disconnectCaldav: (): Promise<DisconnectResult> => invoke('disconnect_caldav'),
  listIcloudEvents: (): Promise<ICloudEvent[]> => invoke('list_icloud_events'),
  /** D-23: legt den Termin an (Status Option) und verknüpft ihn in einem Schritt.
   *  Weicht die Quelle von `expectedSource` ab, wird nichts angelegt (D-25). */
  createEventFromIcloud: (
    icloudEventId: number,
    title: string,
    startAt: string,
    endAt: string,
    location: string | null,
    description: string | null,
    managerNotes: string | null,
    allDay: boolean,
    eventType: string,
    recipientIds: number[],
    expectedSource: ICloudSource,
  ): Promise<CreateFromIcloudOutcome> =>
    invoke('create_event_from_icloud', {
      icloudEventId,
      title,
      startAt,
      endAt,
      location,
      description,
      managerNotes,
      allDay,
      eventType,
      recipientIds,
      expectedSource,
    }),
  checkIcloudChanges: (): Promise<ICloudChangeInfo[]> => invoke('check_icloud_changes'),
  pushBlockersToCaldav: (): Promise<PushCaldavResult> => invoke('push_blockers_to_caldav'),
  pushEventsToCaldav: (): Promise<PushCaldavResult> => invoke('push_events_to_caldav'),
  /** SYNC-01/D-13: alleiniger Voll-Sync-Einstieg -- ersetzt die vormalige
   *  5-Command-Kette im Frontend restlos. notify=true sendet auch die drei
   *  Mail-Loops (NEW/UPDATED/CANCELLED). */
  fullSync: (notify: boolean): Promise<FullSyncResult> => invoke('full_sync', { notify }),
  /** D-06: true, solange nach dem Update noch kein vollstaendiger CalDAV-Re-Push
   *  durchgelaufen ist (nur full_sync loescht das Flag). */
  getCaldavRepushPending: (): Promise<boolean> => invoke('get_caldav_repush_pending'),
  /** D-32: offene Rückfrage nach einem Kontowechsel, sonst null. `account` dient
   *  nur der Antwort und gehört weder in Toasts noch in Logs. */
  getIcloudTransferQuestion: (): Promise<IcloudTransferQuestion | null> =>
    invoke('get_icloud_transfer_question'),
  /** D-32: true = beim nächsten Push übertragen, false = nie. Liefert die Zahl
   *  der beantworteten Termine. */
  answerIcloudTransfer: (account: string, allow: boolean): Promise<number> =>
    invoke('answer_icloud_transfer', { account, allow }),
};

// ---------------------------------------------------------------------------
// Member color palette (Pattern 6 from RESEARCH.md)
// 12 harmonious colors assigned by member index; readable in dark and light mode
// ---------------------------------------------------------------------------

export const MEMBER_COLORS = [
  '#3B82F6', // blue-500
  '#EC4899', // pink-500
  '#F97316', // orange-500
  '#14B8A6', // teal-500
  '#8B5CF6', // violet-500
  '#EF4444', // red-500
  '#84CC16', // lime-500
  '#06B6D4', // cyan-500
  '#F59E0B', // amber-500
  '#6366F1', // indigo-500
  '#D946EF', // fuchsia-500
  '#22C55E', // green-500
];

export function getMemberColor(index: number): string {
  return MEMBER_COLORS[index % MEMBER_COLORS.length];
}

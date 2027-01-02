//! CalDAV HTTP client for iCloud calendar integration.
//!
//! Provides the full iCloud discovery sequence:
//!   1. PROPFIND caldav_url → current-user-principal
//!   2. PROPFIND principal → calendar-home-set (with partition host)
//!   3. PROPFIND calendar-home → list calendars
//!   4. REPORT calendar → fetch events with time-range filter
//!
//! Uses custom HTTP methods (PROPFIND, REPORT) via `reqwest::Method::from_bytes`.

use crate::feed_url::{same_origin, url_host, UrlHost};
use crate::logging::url_for_log;
use base64::Engine;
use icalendar::{Calendar, CalendarComponent, Component, EventLike};
use reqwest::Method;
use std::sync::OnceLock;

use super::types::{CalendarInfo, DiscoveryResult, ICloudEvent};
use super::xml;
use crate::dateutil::date_perhaps_time_to_utc;

// ---------------------------------------------------------------------------
// Custom HTTP Method Singletons (per RESEARCH.md Pitfall 4)
// ---------------------------------------------------------------------------

fn propfind_method() -> &'static Method {
    static METHOD: OnceLock<Method> = OnceLock::new();
    METHOD.get_or_init(|| Method::from_bytes(b"PROPFIND").expect("PROPFIND is valid"))
}

fn report_method() -> &'static Method {
    static METHOD: OnceLock<Method> = OnceLock::new();
    METHOD.get_or_init(|| Method::from_bytes(b"REPORT").expect("REPORT is valid"))
}

// ---------------------------------------------------------------------------
// Auth Helper
// ---------------------------------------------------------------------------

/// Encode Basic Auth credentials as a base64 string.
fn auth_header(username: &str, password: &str) -> String {
    let credentials = format!("{}:{}", username, password);
    base64::engine::general_purpose::STANDARD.encode(credentials)
}

// ---------------------------------------------------------------------------
// Erlaubter Bereich für Zugangsdaten (SEC-06, D-04/D-05)
// ---------------------------------------------------------------------------

/// Meldung für eine abgelehnte Adresse. Nennt nur den Host, nie die ganze
/// Adresse: Sie kann Zugangsdaten enthalten.
pub(crate) fn foreign_address_message(url: &str) -> String {
    let text = "Die Adresse gehört nicht zum verbundenen Kalenderserver. \
                BandCal hat nichts dorthin gesendet.";
    match host_of(url) {
        Some(host) => format!("{text} (Host: {host})"),
        None => text.to_string(),
    }
}

/// Wohin ein [`CalDavClient`] Zugangsdaten schicken darf.
pub enum CredentialScope {
    /// Verbindungstest: jeder https-Host innerhalb der Domain der eingegebenen
    /// Adresse (iCloud-Partitionen, D-04). `user_confirmed`: Der Nutzer hat
    /// genau diese Adresse gerade gesehen und bestätigt (D-25).
    Discovery {
        entered_url: String,
        user_confirmed: bool,
    },
    /// Betrieb: nur Schema, Host und Port des gespeicherten calendar-home
    /// (`settings.caldav_server_url`).
    Home { server_url: String },
}

/// HTTP-Client samt erlaubtem Bereich. Beide Felder sind privat: Wer eine
/// Anfrage mit Zugangsdaten senden will, kommt an [`CredentialScope::check`] nicht
/// vorbei (D-05).
pub struct CalDavClient {
    http: reqwest::Client,
    scope: CredentialScope,
}

impl CredentialScope {
    /// Darf eine Anfrage mit Zugangsdaten an `url` gehen? Dieselbe Regel gilt an
    /// der Request-Grenze und bei der Prüfung der Kalenderadresse.
    pub(crate) fn check(&self, url: &str) -> Result<(), CaldavError> {
        let rejected = || CaldavError::ForeignAddress(foreign_address_message(url));
        let parsed = reqwest::Url::parse(url).map_err(|_| rejected())?;
        if parsed.scheme() != "https" && !is_test_loopback_http(&parsed) {
            return Err(rejected());
        }
        let allowed = match self {
            CredentialScope::Discovery { entered_url, .. } => {
                validate_discovered_url(entered_url, url).is_ok()
            }
            CredentialScope::Home { server_url } => {
                reqwest::Url::parse(server_url).is_ok_and(|home| same_origin(&home, &parsed))
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(rejected())
        }
    }
}

/// Klartext nur im Testbuild und nur zur eigenen Maschine (Fake-Server).
pub(crate) fn is_test_loopback_http(url: &reqwest::Url) -> bool {
    cfg!(test)
        && url.scheme() == "http"
        && matches!(url_host(url), Some(UrlHost::Ip(ip)) if ip.is_loopback())
}

// ---------------------------------------------------------------------------
// Core CalDAV Request
// ---------------------------------------------------------------------------

/// Max akzeptierte HTTP-Response-Größe (Schutz vor Memory-DoS, CWE-400/770).
/// 25 MB ist großzügig für ICS-/CalDAV-Payloads (typisch < 1 MB).
pub(crate) const MAX_HTTP_BODY_BYTES: usize = 25 * 1024 * 1024; // 25 MB

/// Liest den Response-Body in Chunks und bricht ab, sobald MAX_HTTP_BODY_BYTES
/// überschritten wird. Verhindert, dass ein bösartiger Server unbegrenzt streamt
/// und den Speicher erschöpft (CWE-400/770).
///
/// Hinweis: Anders als `response.text()` (charset-bewusst) wird hier per
/// `String::from_utf8_lossy` dekodiert — für UTF-8-XML/ICS-Payloads korrekt;
/// ungültige Bytes werden durch U+FFFD ersetzt.
pub(crate) async fn read_body_capped(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let mut response = response;
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Antwort konnte nicht gelesen werden: {}", e))?
    {
        if buf.len() + chunk.len() > max_bytes {
            return Err(format!(
                "Antwort überschreitet das Größenlimit von {} MB",
                max_bytes / (1024 * 1024)
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Typed CalDAV request error (M-11).
///
/// Lets callers distinguish an authentication failure (HTTP 401 — invalid /
/// expired app-specific password) from any other failure WITHOUT matching on a
/// localized German error string (`e.contains("401")` etc., which silently
/// breaks the moment the message text changes). `Display`/`From<CaldavError>`
/// keep the existing `Result<_, String>` callers working unchanged.
#[derive(Debug)]
pub enum CaldavError {
    /// HTTP 401 — app-specific password invalid or expired.
    Unauthorized,
    /// Die Adresse liegt außerhalb des erlaubten Bereichs, es ging keine Anfrage
    /// hinaus (SEC-06). Nie wie ein 404 behandeln: Die Ressource gibt es
    /// womöglich noch. Enthält die fertige Meldung.
    ForeignAddress(String),
    /// Der Einzelabruf kam an, die 207-Antwort sagt aber weder "da" noch "weg".
    Unusable(String),
    /// Any other failure (network, non-2xx status, size limit, parse, …).
    Other(String),
}

impl CaldavError {
    /// True iff this is an authentication failure (HTTP 401).
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, CaldavError::Unauthorized)
    }
}

impl std::fmt::Display for CaldavError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CaldavError::Unauthorized => {
                write!(
                    f,
                    "App-Passwort ungültig -- bitte in Einstellungen aktualisieren"
                )
            }
            CaldavError::ForeignAddress(s) | CaldavError::Unusable(s) | CaldavError::Other(s) => {
                write!(f, "{}", s)
            }
        }
    }
}

impl std::error::Error for CaldavError {}

impl From<CaldavError> for String {
    fn from(e: CaldavError) -> String {
        e.to_string()
    }
}

/// Send a CalDAV request with the given method, URL, auth, body, and Depth header.
///
/// Handles:
/// - 207 Multi-Status as success (per CalDAV spec)
/// - 401 → typed `CaldavError::Unauthorized` (per locked decision; German text
///   preserved via `Display`)
/// - Other status codes → `CaldavError::Other` with a formatted message
pub async fn caldav_request(
    client: &CalDavClient,
    method: &Method,
    url: &str,
    username: &str,
    password: &str,
    body: &str,
    depth: &str,
) -> Result<String, CaldavError> {
    client.scope.check(url)?;
    // SEC-08 / D-14: Adresse nur gekuerzt, Anfrage und Antwort nur als Laenge.
    log::info!("CalDAV {} {} (Depth: {})", method, url_for_log(url), depth);
    log::debug!("CalDAV Request-Body: {} Bytes", body.len());

    let auth = auth_header(username, password);

    let response = client
        .http
        .request(method.clone(), url)
        .header("Authorization", format!("Basic {}", auth))
        .header("Content-Type", "application/xml; charset=utf-8")
        .header("Depth", depth)
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| {
            let meldung = format!("CalDAV-Anfrage fehlgeschlagen: {}", e);
            // Der reqwest-Fehler nennt sonst die Adresse.
            log::error!("CalDAV-Anfrage fehlgeschlagen: {}", e.without_url());
            CaldavError::Other(meldung)
        })?;

    let status = response.status();
    let text = read_body_capped(response, MAX_HTTP_BODY_BYTES)
        .await
        .map_err(CaldavError::Other)?;

    log::info!("CalDAV Antwort: {} ({} Bytes)", status, text.len());

    if status.as_u16() == 207 || status.is_success() {
        Ok(text)
    } else if status.as_u16() == 401 {
        log::error!("CalDAV 401 -- App-Passwort ungueltig");
        Err(CaldavError::Unauthorized)
    } else {
        log::error!("CalDAV-Fehler {} ({} Bytes Antwort)", status, text.len());
        Err(CaldavError::Other(format_request_error(status, &text)))
    }
}

/// Maximale Anzahl Zeichen des Server-Bodys in einer Fehlermeldung (CAL-10).
const MAX_ERROR_BODY_CHARS: usize = 500;

/// Kappt einen Server-Body fuer Fehlertexte auf hoechstens 500 Unicode-Skalarwerte
/// (CAL-10). Zaehlt Zeichen, nicht Bytes, trennt also nie ein Multibyte-Zeichen.
/// Kein Suffix: die Kappe ist exakt und testbar. `read_body_capped` begrenzt das
/// Lesen (25 MB), diese Funktion begrenzt nur die Meldung, die im Toast landet.
pub(crate) fn cap_error_body(body: &str) -> String {
    body.chars().take(MAX_ERROR_BODY_CHARS).collect()
}

/// Generischer CalDAV-Anfragefehler: Status-Praefix zuerst, danach der gekappte Body.
fn format_request_error(status: impl std::fmt::Display, body: &str) -> String {
    format!("CalDAV-Fehler {}: {}", status, cap_error_body(body))
}

/// CalDAV-PUT-Fehler: Status-Praefix zuerst, danach der gekappte Body.
fn format_put_error(status: impl std::fmt::Display, body: &str) -> String {
    format!("CalDAV PUT-Fehler {}: {}", status, cap_error_body(body))
}

/// CalDAV-DELETE-Fehler: Status-Praefix zuerst, danach der gekappte Body.
fn format_delete_error(status: impl std::fmt::Display, body: &str) -> String {
    format!("CalDAV DELETE-Fehler {}: {}", status, cap_error_body(body))
}

// ---------------------------------------------------------------------------
// Discovery: Principal + Calendar-Home
// ---------------------------------------------------------------------------

/// Run the iCloud CalDAV discovery sequence:
///   Step 1: PROPFIND caldav_url Depth:0 → current-user-principal
///   Step 2: PROPFIND principal Depth:0 → calendar-home-set
///
/// Returns a `DiscoveryResult` with the principal path and full calendar-home URL.
///
/// NOTE: The calendar-home-set from iCloud contains the FULL URL including the
/// partition host (e.g., `https://p34-caldav.icloud.com:443/12345/calendars/`).
/// This must be used directly — do NOT reconstruct from the original host (Pitfall 1).
pub async fn discover(
    client: &CalDavClient,
    caldav_url: &str,
    username: &str,
    password: &str,
) -> Result<DiscoveryResult, String> {
    log::info!(
        "CalDAV Discovery gestartet fuer {}",
        url_for_log(caldav_url)
    );

    // H-5: never send Basic-Auth credentials over a non-HTTPS URL. The first
    // PROPFIND below carries the iCloud app-specific password; a typo'd or
    // attacker-supplied `http://` (or otherwise non-HTTPS) caldav_url would leak
    // it in cleartext / off the intended host. The discovered principal/home
    // URLs are bound separately by validate_discovered_url; this guards the
    // user-entered anchor itself, BEFORE any credentialed request.
    if !caldav_url.starts_with("https://") {
        return Err(format!(
            "Unsichere CalDAV-URL (nur HTTPS erlaubt): {}",
            caldav_url
        ));
    }

    // Step 1: Get current-user-principal
    let resp = caldav_request(
        client,
        propfind_method(),
        caldav_url,
        username,
        password,
        xml::PROPFIND_PRINCIPAL,
        "0",
    )
    .await?;

    let principal_path = xml::parse_principal(&resp)?;

    // Step 2: Construct principal URL (resolve relative href against caldav_url host)
    let principal_url = resolve_url(caldav_url, &principal_path)?;

    // H02: bind the principal URL to the user-entered domain BEFORE the second
    // credentialed PROPFIND, so a malicious current-user-principal href cannot
    // redirect credentials off-domain.
    validate_discovered_url(caldav_url, &principal_url)?;

    // Step 3: Get calendar-home-set from principal
    let resp = caldav_request(
        client,
        propfind_method(),
        &principal_url,
        username,
        password,
        xml::PROPFIND_CALENDAR_HOME,
        "0",
    )
    .await?;

    let calendar_home_url = xml::parse_calendar_home(&resp)?;

    // The parsed calendar-home may be relative OR absolute. Normalize it against
    // the already-validated principal origin (no-op for absolute hrefs), then bind
    // it to the user-entered domain before it is logged, returned, and stored in
    // settings.caldav_server_url for all subsequent credentialed requests (H02).
    let calendar_home_url = resolve_url(&principal_url, &calendar_home_url)?;
    validate_discovered_url(caldav_url, &calendar_home_url)?;

    log::info!(
        "CalDAV Discovery erfolgreich: home={}",
        url_for_log(&calendar_home_url)
    );

    Ok(DiscoveryResult {
        principal_path,
        calendar_home_url,
    })
}

// ---------------------------------------------------------------------------
// List Calendars
// ---------------------------------------------------------------------------

/// List all calendars that support VEVENT under the given calendar-home URL.
pub async fn list_calendars(
    client: &CalDavClient,
    calendar_home_url: &str,
    username: &str,
    password: &str,
) -> Result<Vec<CalendarInfo>, String> {
    let resp = caldav_request(
        client,
        propfind_method(),
        calendar_home_url,
        username,
        password,
        xml::PROPFIND_LIST_CALENDARS,
        "1",
    )
    .await?;

    let calendars = xml::parse_calendar_list(&resp);
    log::info!("Kalender abgefragt: {} gefunden", calendars.len());
    Ok(calendars)
}

// ---------------------------------------------------------------------------
// Fetch CTag (CAL-05)
// ---------------------------------------------------------------------------

/// Read the CTag of one calendar collection via PROPFIND Depth 0 (CAL-05).
///
/// `Ok(None)` means the server answered but sent no (usable) CTag -- callers
/// must treat that exactly like an error: no short-circuit, full REPORT.
/// The response body goes through `caldav_request` and thus `read_body_capped`.
pub async fn fetch_ctag(
    client: &CalDavClient,
    calendar_url: &str,
    username: &str,
    password: &str,
) -> Result<Option<String>, CaldavError> {
    let resp = caldav_request(
        client,
        propfind_method(),
        calendar_url,
        username,
        password,
        xml::PROPFIND_CTAG,
        "0",
    )
    .await?;
    Ok(xml::parse_ctag(&resp))
}

// ---------------------------------------------------------------------------
// Fetch Events
// ---------------------------------------------------------------------------

/// Result of [`fetch_events`]: parsed events for upsert, plus raw-uid/count
/// bookkeeping so the caller can distinguish "no longer on iCloud" from
/// "present on iCloud but unparsable" (D-07/CAL-03) -- a single ICS parse
/// failure must never be mistaken for a remote deletion.
pub struct FetchEventsResult {
    /// Successfully parsed events (unchanged from the old `fetch_events` return).
    pub events: Vec<ICloudEvent>,
    /// One identifier per RAW XML entry (UID if parsable, else the href),
    /// regardless of whether that entry's ICS body parsed into an `ICloudEvent`.
    /// Deletion-detection callers should build their "still alive on iCloud"
    /// UID set from this, not from `events`.
    pub raw_uids: Vec<String>,
    /// Total number of raw `<response>` entries returned by the REPORT.
    pub raw_count: usize,
    /// Number of raw entries that parsed into an `ICloudEvent` (== `events.len()`).
    pub parsed_count: usize,
    /// D-24: Eintraege ohne Kalenderdaten, siehe [`CalendarEntries`]. Weder in
    /// `raw_count` noch in `raw_uids` enthalten.
    pub empty_count: usize,
}

/// Extract the UID from a raw ICS VEVENT fragment without requiring a full
/// calendar parse (D-07: used as the `raw_uids` fallback identifier when
/// `parse_ics_event` fails on the very same fragment).
///
/// SEC-05/D-12: works on UNFOLDED text (`icalendar::parser::unfold`), the same
/// view `Calendar::from_str` has, so a folded UID line yields the full value
/// that `parse_ics_event` also returns -- otherwise the deletion bookkeeping
/// (`raw_uids`) would hold a truncated UID and delete the freshly written row
/// in the same run. The property name is the part before the first `:` or `;`
/// and must equal `UID` ASCII-case-insensitively (so `UID;X-FOO=bar:abc` and
/// `uid:abc` match, `X-ALT-UID:zzz` does not). The value is everything after
/// the first `:`, trimmed. Simple rule: a quoted parameter value containing
/// `:` is not handled (unusual for UID). Returns `None` if no UID line exists.
fn extract_uid_from_ics(ics_data: &str) -> Option<String> {
    let unfolded = icalendar::parser::unfold(ics_data);
    for line in unfolded.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(name_end) = line.find([':', ';']) else {
            continue;
        };
        if !line[..name_end].eq_ignore_ascii_case("UID") {
            continue;
        }
        // Wert = Rest nach dem ersten ':' (nach etwaigen Parametern).
        if let Some(colon) = line.find(':') {
            return Some(line[colon + 1..].trim().to_string());
        }
    }
    None
}

/// One raw CalDAV REPORT entry, before any ICS parse (07-02, D-02).
///
/// `uid` is the UNFOLDED UID from [`extract_uid_from_ics`]; `None` if the entry
/// carries no UID line. Even unparsable entries are returned, so callers can
/// keep their deletion bookkeeping (raw UIDs) independent from parse success.
pub struct RawEntry {
    pub href: String,
    pub etag: String,
    pub ics: String,
    pub uid: Option<String>,
}

/// Antwort eines Kalender-REPORTs.
pub struct CalendarEntries {
    /// Alle Eintraege mit Kalenderdaten, auch unlesbare (D-02).
    pub entries: Vec<RawEntry>,
    /// D-24: Eintraege ohne Kalenderdaten (ohne UID, keinem Termin zuzuordnen).
    pub empty_count: usize,
}

/// Vollstaendige Antwort aus fertigen Eintraegen (Tests des Blocker-Pulls).
impl From<Vec<RawEntry>> for CalendarEntries {
    fn from(entries: Vec<RawEntry>) -> Self {
        CalendarEntries {
            entries,
            empty_count: 0,
        }
    }
}

/// REPORT a calendar within a time range and return every response entry raw
/// (href, etag, ICS text, unfolded UID) -- unparsable entries included (D-02).
/// Entries without calendar data are only counted (D-24).
///
/// `calendar_url` is the full URL to the calendar resource
/// (e.g., `https://p34-caldav.icloud.com/12345/calendars/ABC-DEF/`).
/// `start_utc` and `end_utc` must be in CalDAV format: `YYYYMMDDTHHMMSSZ`.
pub async fn fetch_calendar_entries(
    client: &CalDavClient,
    calendar_url: &str,
    username: &str,
    password: &str,
    start_utc: &str,
    end_utc: &str,
) -> Result<CalendarEntries, CaldavError> {
    let query_body = xml::build_calendar_query(start_utc, end_utc);

    let resp = caldav_request(
        client,
        report_method(),
        calendar_url,
        username,
        password,
        &query_body,
        "1",
    )
    .await?;

    let report = xml::parse_calendar_events(&resp, calendar_url).map_err(CaldavError::Other)?;
    let entries = report
        .events
        .into_iter()
        .map(|(href, etag, ics)| RawEntry {
            uid: extract_uid_from_ics(&ics),
            href,
            etag,
            ics,
        })
        .collect();
    Ok(CalendarEntries {
        entries,
        empty_count: report.empty_count,
    })
}

/// Antwort auf den Abruf einer einzelnen Ressource.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FetchedResource {
    /// `etag` unveraendert samt Anfuehrungszeichen; ein leeres gilt als keines.
    Found { ics: String, etag: Option<String> },
    /// Der Server meldet die Adresse als nicht (mehr) vorhanden.
    Gone,
}

/// Holt genau eine Ressource des Kalenders (`calendar-multiget`). Alles, was
/// nicht eindeutig "da" oder "weg" ist, ist ein Fehler.
pub(crate) async fn fetch_calendar_resource(
    client: &CalDavClient,
    calendar_url: &str,
    href: &str,
    username: &str,
    password: &str,
) -> Result<FetchedResource, CaldavError> {
    let body = xml::build_calendar_multiget(href);
    let resp = caldav_request(
        client,
        report_method(),
        calendar_url,
        username,
        password,
        &body,
        "1",
    )
    .await?;

    let report = xml::parse_calendar_events(&resp, calendar_url).map_err(|e| {
        log::warn!("CalDAV-Einzelabruf: Antwort nicht lesbar");
        CaldavError::Unusable(e)
    })?;
    let (found_count, missing_count) = (report.events.len(), report.missing_hrefs.len());
    let asked = |other: &str| xml::same_resource(calendar_url, href, other);
    let found = report.events.into_iter().find(|(h, _, _)| asked(h));
    match found {
        Some((_, etag, ics)) if report.empty_count == 0 => Ok(FetchedResource::Found {
            ics,
            etag: Some(etag).filter(|e| !e.is_empty()),
        }),
        None if report.missing_hrefs.iter().any(|h| asked(h)) => Ok(FetchedResource::Gone),
        _ => {
            log::warn!(
                "CalDAV-Einzelabruf ohne verwertbare Antwort ({} mit Daten, {} leer, {} als fehlend gemeldet)",
                found_count,
                report.empty_count,
                missing_count
            );
            Err(CaldavError::Unusable(
                "CalDAV-Abruf ohne verwertbare Antwort".to_string(),
            ))
        }
    }
}

/// Fetch events from a specific calendar within a time range.
///
/// Fetches the raw entries via [`fetch_calendar_entries`] and parses the
/// VCALENDAR/VEVENT data of ALL entries in ONE
/// `tauri::async_runtime::spawn_blocking` (D-09, no async worker is blocked by
/// the parse of a large REPORT). Parsing goes through `ics_guard` (depth limit,
/// SEC-02) inside [`parse_ics_event`]. The size limit here is only the REPORT cap
/// `MAX_HTTP_BODY_BYTES`; the stricter per-entry `MAX_ICS_ENTRY_BYTES` applies to
/// the blocker pull only (review WR-02: events with large inline attachments
/// were imported before phase 7 and must not freeze).
pub async fn fetch_events(
    client: &CalDavClient,
    calendar_url: &str,
    username: &str,
    password: &str,
    start_utc: &str,
    end_utc: &str,
) -> Result<FetchEventsResult, CaldavError> {
    let CalendarEntries {
        entries,
        empty_count,
    } = fetch_calendar_entries(client, calendar_url, username, password, start_utc, end_utc)
        .await?;
    let raw_count = entries.len();

    // D-07: every raw entry contributes an identifier to raw_uids regardless
    // of whether it parses below -- a parse-skip must still count as "lebt
    // noch auf iCloud" for deletion-detection purposes.
    let raw_uids: Vec<String> = entries
        .iter()
        .map(|entry| entry.uid.clone().unwrap_or_else(|| entry.href.clone()))
        .collect();

    let events = tauri::async_runtime::spawn_blocking(move || {
        let mut events = Vec::new();
        for entry in entries {
            match parse_ics_event(&entry.ics) {
                Some(mut ev) => {
                    ev.href = Some(entry.href);
                    ev.etag = Some(entry.etag);
                    ev.raw_ics = Some(entry.ics);
                    events.push(ev);
                }
                None => {
                    log::warn!(
                        "iCloud-Eintrag {} uebersprungen (kein VEVENT parsebar): data_len={}",
                        entry.uid.as_deref().unwrap_or("ohne UID"),
                        entry.ics.len()
                    );
                }
            }
        }
        events
    })
    .await
    .map_err(|e| CaldavError::Other(format!("ICS-Parse-Task fehlgeschlagen: {e}")))?;

    log::info!(
        "iCloud Events: {} von {} XML-Eintraegen erfolgreich geparst",
        events.len(),
        raw_count
    );

    Ok(FetchEventsResult {
        parsed_count: events.len(),
        events,
        raw_uids,
        raw_count,
        empty_count,
    })
}

// ---------------------------------------------------------------------------
// ICS Parsing Helper
// ---------------------------------------------------------------------------

/// SEC-08 / D-14: Ursache eines abgelehnten ICS-Eintrags fuers Log. Der
/// Parserfehler selbst zitiert Kalenderzeilen und darf dort nie hin; die
/// Meldungen der Vorpruefung enthalten nur Zahlen.
pub(crate) fn ics_reject_for_log(ics: &str, max_bytes: usize) -> String {
    crate::ics_guard::check_ics_limits(ics, max_bytes)
        .err()
        .unwrap_or_else(|| "Syntaxfehler".to_string())
}

/// Parse a single VCALENDAR/VEVENT ICS string into an `ICloudEvent`.
///
/// Uses the `icalendar` crate's parser (same approach as blockers.rs feed sync).
/// Extracts SUMMARY, DTSTART, DTEND, LOCATION, DESCRIPTION, UID.
fn parse_ics_event(ics_data: &str) -> Option<ICloudEvent> {
    log::debug!("parse_ics_event: input ({} bytes)", ics_data.len());

    // SEC-02/D-09/D-11: Tiefen-/Groessen-Vorpruefung vor dem rekursiven Parser;
    // Err zaehlt als uebersprungen (None) und greift in die Loeschsperre.
    // Review WR-02: Groessenlimit ist hier nur die REPORT-Kappe, nicht das
    // 1-MiB-Blocker-Limit -- Events mit grossen Anhaengen parsen wie vor Phase 7.
    let calendar: Calendar =
        match crate::ics_guard::parse_calendar_checked(ics_data, MAX_HTTP_BODY_BYTES) {
            Ok(cal) => cal,
            Err(_) => {
                let ursache = ics_reject_for_log(ics_data, MAX_HTTP_BODY_BYTES);
                log::warn!(
                    "ICS-Parse fehlgeschlagen ({} Bytes): {}",
                    ics_data.len(),
                    ursache
                );
                return None;
            }
        };

    log::debug!("ICS geparst: {} Komponenten", calendar.components.len());

    for component in &calendar.components {
        if let CalendarComponent::Event(event) = component {
            // Get UID (required)
            let uid = event.get_uid()?.to_string();

            // Get DTSTART (required)
            let dtstart = event.get_start()?;
            let all_day = matches!(dtstart, icalendar::DatePerhapsTime::Date(_));
            let start_at = date_perhaps_time_to_utc(dtstart.clone(), false);

            // Get DTEND (or compute default)
            let end_at = match event.get_end() {
                Some(dtend) => {
                    let converted = date_perhaps_time_to_utc(dtend, true);
                    // D-13 / EVT-05: ein ganztaegiger VEVENT mit DTEND == DTSTART
                    // (RFC-widrig, aber im Wild vorhanden) landet durch die
                    // exklusive-Ende-Regel (-1 Tag) am Vortag und endet damit vor
                    // seinem Beginn. Auf den Starttag T23:59:59.000Z normalisieren
                    // (gleiches Format wie der Zweig ohne DTEND). Beide Werte sind
                    // kanonisch `.000Z`, der String-Vergleich ist also korrekt.
                    if all_day && converted < start_at {
                        format!("{}T23:59:59.000Z", &start_at[..10])
                    } else {
                        converted
                    }
                }
                None => {
                    if all_day {
                        // All-day without DTEND: same day at 23:59:59
                        // Z suffix = Berlin local time (project convention), no timezone conversion
                        if let icalendar::DatePerhapsTime::Date(d) = dtstart {
                            use chrono::Datelike;
                            format!("{}-{:02}-{:02}T23:59:59.000Z", d.year(), d.month(), d.day())
                        } else {
                            start_at.clone()
                        }
                    } else {
                        // Timed without DTEND: start + 1 hour.
                        // H-11: format the canonical `.000Z` form, not
                        // `.to_rfc3339()` (which emits `+00:00`). The non-canonical
                        // suffix broke lexical range comparisons against the
                        // `.000Z` literals used in sync_caldav_inner / list_icloud_events.
                        use chrono::{DateTime, FixedOffset};
                        let s: DateTime<FixedOffset> = DateTime::parse_from_rfc3339(&start_at)
                            .unwrap_or_else(|_| {
                                DateTime::parse_from_rfc3339("1970-01-01T00:00:00+00:00").unwrap()
                            });
                        crate::dateutil::format_utc_canonical(
                            (s + chrono::Duration::hours(1)).to_utc(),
                        )
                    }
                }
            };

            // Get optional properties
            // D-13 / EVT-05: an empty or whitespace-only SUMMARY must fall back
            // too -- create_event now rejects blank titles, so a raw "" would
            // make an importable iCloud event fail on batch forward.
            let title = event
                .get_summary()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Kein Titel")
                .to_string();

            let location = event.get_location().map(|s| s.to_string());
            let description = event.get_description().map(|s| s.to_string());

            return Some(ICloudEvent {
                uid,
                etag: None, // filled by caller
                href: None, // filled by caller
                title,
                start_at,
                end_at,
                location,
                description,
                all_day,
                raw_ics: None, // filled by caller
            });
        }
    }

    let component_types: Vec<&str> = calendar
        .components
        .iter()
        .map(|c| match c {
            CalendarComponent::Event(_) => "VEVENT",
            CalendarComponent::Todo(_) => "VTODO",
            CalendarComponent::Venue(_) => "VENUE",
            _ => "OTHER",
        })
        .collect();
    log::warn!(
        "Kein VEVENT gefunden in ICS mit {} Komponenten: {:?}",
        calendar.components.len(),
        component_types
    );

    None
}

// ---------------------------------------------------------------------------
// URL Resolution Helper
// ---------------------------------------------------------------------------

/// Resolve a relative path against a base URL.
///
/// An absolute `https://` address is returned as-is; otherwise the scheme and
/// authority of `base_url` are prepended.
///
/// Zurueck geht immer der Text der Eingaben, nie die Ausgabe des Parsers:
/// Gespeicherte hrefs werden als Text verglichen, ein neu geschriebener Port
/// (`:443` faellt weg) loeschte Push-Log-Zeilen. Der Parser prueft nur, dass das
/// Ergebnis denselben Origin hat wie die Basis (SEC-01, D-01).
pub fn resolve_url(base_url: &str, path: &str) -> Result<String, String> {
    if path.starts_with("http://") {
        // Defense-in-depth (H02 / CWE-319): never send credentials over cleartext.
        return Err(format!("Unsichere CalDAV-URL (kein HTTPS): {}", path));
    }
    if path.starts_with("https://") {
        return match host_of(path) {
            Some(_) => Ok(path.to_string()),
            None => Err("Ungültige CalDAV-Adresse vom Server.".to_string()),
        };
    }

    let invalid_base = || format!("Ungültige CalDAV-URL: {}", base_url);
    // e.g., "https://caldav.icloud.com/foo" → "https://caldav.icloud.com"
    let authority_start = base_url.find("://").ok_or_else(invalid_base)? + 3;
    let authority_len = base_url[authority_start..]
        .find(['/', '?', '#', '\\'])
        .unwrap_or(base_url.len() - authority_start);
    // Bei `https:///dav/` laese der Parser das erste Pfadstueck als Host.
    if authority_len == 0 {
        return Err(invalid_base());
    }
    let origin = &base_url[..authority_start + authority_len];

    // Ensure path starts with /
    let separator = if path.starts_with('/') { "" } else { "/" };
    let resolved = format!("{origin}{separator}{path}");

    let base = reqwest::Url::parse(base_url).map_err(|_| invalid_base())?;
    match reqwest::Url::parse(&resolved) {
        Ok(url) if same_origin(&base, &url) => Ok(resolved),
        _ => Err("Ungültige CalDAV-Adresse vom Server.".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Discovery URL Validation (H02: SSRF / credential-exfil hardening, CWE-918/522/319)
// ---------------------------------------------------------------------------

/// Host of an absolute URL as reqwest will address it (SEC-01), IPv6 without
/// brackets.
///
/// Returns `None` for relative paths or URLs without a parseable host.
///   "https://caldav.icloud.com/foo"        -> Some("caldav.icloud.com")
///   "https://p34-caldav.icloud.com:443/x"  -> Some("p34-caldav.icloud.com")
///   "https://a.example:x@b.example/"       -> Some("b.example")
///   "https://[::1]:8443/dav"               -> Some("::1")
///   "/relative/path"                       -> None
fn host_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    url_host(&parsed).map(|host| host.to_string())
}

/// Compute the registrable domain (last two dot-labels) of a host.
///
/// Output is lowercased: hostnames are case-insensitive (RFC 4343), so this
/// normalizes both sides of the domain equality check in `validate_discovered_url`
/// and prevents a mixed-case user-entered anchor (e.g. "DAV.EXAMPLE.ORG") from
/// failing to match the lowercase host the server returns.
///
///   "caldav.icloud.com"     -> "icloud.com"
///   "p34-caldav.icloud.com" -> "icloud.com"
///   "DAV.EXAMPLE.ORG"       -> "example.org"
///   "localhost"             -> "localhost"  (fewer than 2 labels: return as-is)
fn registrable_domain(host: &str) -> String {
    // L08: IP literals (IPv4 and IPv6) compare as whole tokens, never label-split.
    // Without this guard, "192.168.0.1" would reduce to "0.1" and "::1" / IPv4-mapped
    // IPv6 forms would compare in weird ways.
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_lowercase();
    }
    // `host.example.` und `host.example` sind derselbe Name. Ohne das Kürzen
    // hieße die Domain `example.` und bei `a.com.` nur `com.`.
    let host = host.trim_end_matches('.');
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2 {
        host.to_lowercase()
    } else {
        format!(
            "{}.{}",
            labels[labels.len() - 2].to_lowercase(),
            labels[labels.len() - 1].to_lowercase()
        )
    }
}

/// Validate that a server-discovered absolute URL is safe to send credentials to.
///
/// Binds `candidate` to the scheme (HTTPS) and registrable domain of `anchor`
/// (the user-entered, trusted caldav_url). Rejects:
/// - non-HTTPS candidates (CWE-319 cleartext credential exposure / http downgrade)
/// - candidates whose host is missing/unparseable
/// - candidates outside the anchor's registrable domain (SSRF / suffix-confusion)
///
/// Accepts the legitimate iCloud partition-host case where the discovery host
/// (caldav.icloud.com) differs from the calendar-home host (pNN-caldav.icloud.com)
/// but shares the `icloud.com` registrable domain.
pub(crate) fn validate_discovered_url(anchor: &str, candidate: &str) -> Result<(), String> {
    let no_host = || format!("Discovery-Ziel hat keinen gültigen Host: {}", candidate);
    let parsed = reqwest::Url::parse(candidate).map_err(|_| no_host())?;
    if parsed.scheme() != "https" {
        return Err(format!(
            "Unsicheres Discovery-Ziel (kein HTTPS): {}",
            candidate
        ));
    }

    let candidate_host = url_host(&parsed).ok_or_else(no_host)?.to_string();
    let anchor_host = host_of(anchor).ok_or_else(|| {
        format!(
            "Konfigurierte CalDAV-URL hat keinen gültigen Host: {}",
            anchor
        )
    })?;

    if registrable_domain(&candidate_host) != registrable_domain(&anchor_host) {
        return Err(format!(
            "Discovery-Ziel liegt außerhalb der konfigurierten Domain: {}",
            candidate
        ));
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// CalDAV PUT (create/update resource)
// ---------------------------------------------------------------------------

/// PUT a VCALENDAR resource to a CalDAV server.
/// `resource_url` is the full URL for the .ics resource.
/// `ics_body` is the complete VCALENDAR string.
/// `etag` is optional -- if provided, sets If-Match header for conditional update.
/// Returns the new ETag from the response (if server provides it).
pub async fn caldav_put(
    client: &CalDavClient,
    resource_url: &str,
    username: &str,
    password: &str,
    ics_body: &str,
    etag: Option<&str>,
) -> Result<Option<String>, String> {
    client.scope.check(resource_url)?;
    log::info!("CalDAV PUT {}", url_for_log(resource_url));
    log::debug!("CalDAV PUT Body: {} Bytes", ics_body.len());

    let auth = auth_header(username, password);

    let mut request = client
        .http
        .put(resource_url)
        .header("Authorization", format!("Basic {}", auth))
        .header("Content-Type", "text/calendar; charset=utf-8");

    // Conditional headers: If-Match for updates, If-None-Match:* for new resources
    if let Some(etag_val) = etag {
        request = request.header("If-Match", etag_val);
    } else {
        request = request.header("If-None-Match", "*");
    }

    let response = request
        .body(ics_body.to_string())
        .send()
        .await
        .map_err(|e| format!("CalDAV PUT fehlgeschlagen: {}", e))?;

    let status = response.status();

    if status.as_u16() == 201 || status.as_u16() == 204 {
        // Success: extract ETag from response headers
        let new_etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim_matches('"').to_string());
        log::info!("CalDAV PUT erfolgreich: ETag={:?}", new_etag);
        Ok(new_etag)
    } else if status.as_u16() == 412 {
        // Precondition failed (stale ETag or If-None-Match conflict).
        // Retry as unconditional PUT to force create/update.
        log::warn!("CalDAV PUT 412 -- Retry ohne Bedingung");
        let retry = client
            .http
            .put(resource_url)
            .header("Authorization", format!("Basic {}", auth))
            .header("Content-Type", "text/calendar; charset=utf-8")
            .body(ics_body.to_string())
            .send()
            .await
            .map_err(|e| format!("CalDAV PUT retry fehlgeschlagen: {}", e))?;

        let retry_status = retry.status();
        if retry_status.as_u16() == 201 || retry_status.as_u16() == 204 {
            let new_etag = retry
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim_matches('"').to_string());
            log::info!("CalDAV PUT Retry erfolgreich: ETag={:?}", new_etag);
            return Ok(new_etag);
        }
        log::error!("CalDAV PUT-Fehler nach Retry: {}", retry_status);
        Err(format!(
            "CalDAV PUT-Fehler nach Retry {}: Kalender-Eintrag konnte nicht geschrieben werden",
            retry_status
        ))
    } else if status.as_u16() == 401 {
        Err("App-Passwort ungültig -- bitte in Einstellungen aktualisieren".to_string())
    } else {
        let text = read_body_capped(response, MAX_HTTP_BODY_BYTES)
            .await
            .unwrap_or_else(|_| "Keine Details".to_string());
        log::warn!(
            "CalDAV PUT-Fehler {} ({} Bytes Antwort)",
            status,
            text.len()
        );
        Err(format_put_error(status, &text))
    }
}

// ---------------------------------------------------------------------------
// CalDAV DELETE (remove resource)
// ---------------------------------------------------------------------------

/// Ergebnis eines [`caldav_delete_if_unchanged`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteOutcome {
    /// 204 oder 404: die Ressource ist weg.
    Gone,
    /// 412: `If-Match` abgelehnt, nichts geloescht.
    Changed,
}

/// Ein einzelnes DELETE ohne Wiederholung. Mit `etag` traegt es `If-Match`
/// (Wert unveraendert).
pub(crate) async fn caldav_delete_if_unchanged(
    client: &CalDavClient,
    resource_url: &str,
    username: &str,
    password: &str,
    etag: Option<&str>,
) -> Result<DeleteOutcome, String> {
    client.scope.check(resource_url)?;
    log::info!("CalDAV DELETE {}", url_for_log(resource_url));

    let auth = auth_header(username, password);

    let mut request = client
        .http
        .delete(resource_url)
        .header("Authorization", format!("Basic {}", auth));

    if let Some(etag_val) = etag {
        request = request.header("If-Match", etag_val);
    }

    let response = request.send().await.map_err(|e| {
        let meldung = format!("CalDAV DELETE fehlgeschlagen: {}", e);
        // Ohne den Fehlertext: er nennt die Adresse.
        log::warn!("CalDAV DELETE ohne Antwort vom Server");
        meldung
    })?;

    let status = response.status();

    if status.as_u16() == 204 || status.as_u16() == 404 {
        // 204 = deleted, 404 = already gone -- both are success
        log::info!("CalDAV DELETE erfolgreich (Status {})", status);
        Ok(DeleteOutcome::Gone)
    } else if status.as_u16() == 412 {
        log::info!(
            "CalDAV DELETE abgelehnt (Status {}), Stand geaendert",
            status
        );
        Ok(DeleteOutcome::Changed)
    } else if status.as_u16() == 401 {
        log::warn!("CalDAV DELETE abgelehnt (Status {})", status);
        Err("App-Passwort ungültig -- bitte in Einstellungen aktualisieren".to_string())
    } else {
        let text = read_body_capped(response, MAX_HTTP_BODY_BYTES)
            .await
            .unwrap_or_else(|_| "Keine Details".to_string());
        log::warn!(
            "CalDAV DELETE-Fehler {} ({} Bytes Antwort)",
            status,
            text.len()
        );
        Err(format_delete_error(status, &text))
    }
}

/// DELETE a VCALENDAR resource from a CalDAV server.
/// `resource_url` is the full URL of the .ics resource to delete.
/// `etag` is optional -- if provided, sets If-Match for conditional delete.
/// A 412 is retried without If-Match: only for BandCal's own copies, never for
/// an iCloud source (D-44, see [`caldav_delete_if_unchanged`]).
pub async fn caldav_delete(
    client: &CalDavClient,
    resource_url: &str,
    username: &str,
    password: &str,
    etag: Option<&str>,
) -> Result<(), String> {
    match caldav_delete_if_unchanged(client, resource_url, username, password, etag).await? {
        DeleteOutcome::Gone => Ok(()),
        DeleteOutcome::Changed => {
            // Precondition failed (stale ETag). Retry without If-Match (last-writer-wins,
            // same pattern as caldav_put).
            log::warn!("CalDAV DELETE 412 -- Retry ohne If-Match");
            let retry = client
                .http
                .delete(resource_url)
                .header(
                    "Authorization",
                    format!("Basic {}", auth_header(username, password)),
                )
                .send()
                .await
                .map_err(|e| format!("CalDAV DELETE retry fehlgeschlagen: {}", e))?;

            let retry_status = retry.status();
            if retry_status.as_u16() == 204 || retry_status.as_u16() == 404 {
                log::info!("CalDAV DELETE Retry erfolgreich (Status {})", retry_status);
                Ok(())
            } else {
                log::error!("CalDAV DELETE-Fehler nach Retry: {}", retry_status);
                Err(format!(
                    "CalDAV DELETE-Fehler nach Retry {}: Kalender-Eintrag konnte nicht gelöscht werden",
                    retry_status
                ))
            }
        }
    }
}

/// Build the client for CalDAV requests, bound to `scope` (SEC-06).
///
/// Uses `redirect::Policy::none()` per RESEARCH.md recommendation:
/// iCloud returns partition server URLs in XML content (not via HTTP redirects),
/// so we handle routing manually.
pub fn build_caldav_client(scope: CredentialScope) -> Result<CalDavClient, String> {
    // SEC-06 / D-25: Rückhalt an der engsten Stelle. Ohne Client keine Anfrage.
    match &scope {
        CredentialScope::Home { server_url } => {
            crate::server_trust::require_caldav_home(server_url).map_err(|e| e.to_string())?;
        }
        // Verbindungstest: Ohne sichtbare Bestätigung nur an eine Origin, die
        // das Passwort schon bekommt. Die Adresse kann aus der Datenbank sein.
        CredentialScope::Discovery {
            entered_url,
            user_confirmed,
        } => {
            if !user_confirmed {
                crate::server_trust::require_caldav_entered(entered_url)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // D-06: ein nicht erreichbarer Server wird früh aufgegeben, das
        // Gesamtlimit je Anfrage bleibt.
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("HTTP-Client-Fehler: {}", e))?;
    log::debug!("CalDAV HTTP-Client erstellt");
    Ok(CalDavClient { http, scope })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CAL-10: Grenzen 0/499/500/501 — 499 und 500 unveraendert, 501 auf exakt 500
    /// gekappt, leer bleibt leer; ein 500-Zeichen-Body wird nicht als gekappt markiert.
    #[test]
    fn cal10_cap_boundaries() {
        assert_eq!(cap_error_body(""), "");
        for n in [499usize, 500] {
            let body = "a".repeat(n);
            assert_eq!(cap_error_body(&body), body, "{n} Zeichen unveraendert");
        }
        let capped = cap_error_body(&"a".repeat(501));
        assert_eq!(capped.chars().count(), 500);
        assert_eq!(capped, "a".repeat(500));
        // Nachbarschaft: genau 500 Zeichen -> kein Kuerzungs-Marker im Endstring
        let msg = format_request_error(502, &"a".repeat(500));
        assert_eq!(msg, format!("CalDAV-Fehler 502: {}", "a".repeat(500)));
        // Leerer Body: Praefix bleibt intakt
        assert_eq!(format_put_error(500, ""), "CalDAV PUT-Fehler 500: ");
    }

    /// CAL-10: die Kappe zaehlt Unicode-Skalarwerte, nie Bytes.
    #[test]
    fn cal10_cap_counts_chars_not_bytes() {
        let body = "ä".repeat(600); // 1200 Bytes
        let capped = cap_error_body(&body);
        assert_eq!(capped.chars().count(), 500);
        assert_eq!(capped, "ä".repeat(500));
        assert_eq!(capped.len(), 1000);
    }

    /// CAL-10: alle drei Produktiv-Formatter kappen und setzen den Status zuerst.
    #[test]
    fn cal10_status_prefix_precedes_body() {
        let big = "x".repeat(5000);
        let put = format_put_error(412, &big);
        assert!(put.starts_with("CalDAV PUT-Fehler 412: "));
        assert_eq!(put.chars().count(), "CalDAV PUT-Fehler 412: ".len() + 500);
        let del = format_delete_error(404, &big);
        assert!(del.starts_with("CalDAV DELETE-Fehler 404: "));
        assert_eq!(
            del.chars().count(),
            "CalDAV DELETE-Fehler 404: ".len() + 500
        );
        let req = format_request_error(500, &big);
        assert!(req.starts_with("CalDAV-Fehler 500: "));
        assert_eq!(req.chars().count(), "CalDAV-Fehler 500: ".len() + 500);
    }

    /// M-11: the typed CalDAV error distinguishes auth failures structurally,
    /// while `Display`/`From` preserve the German text for `Result<_, String>`
    /// callers (discover/list_calendars) that propagate via `?`.
    #[test]
    fn caldav_error_is_unauthorized_and_display() {
        assert!(CaldavError::Unauthorized.is_unauthorized());
        assert!(!CaldavError::Other("boom".to_string()).is_unauthorized());

        let auth_msg: String = CaldavError::Unauthorized.into();
        assert!(auth_msg.contains("App-Passwort ungültig"));

        let other_msg: String = CaldavError::Other("CalDAV-Fehler 500: x".to_string()).into();
        assert_eq!(other_msg, "CalDAV-Fehler 500: x");
    }

    /// H-11: a timed VEVENT with no DTEND must default to start + 1h in the
    /// canonical `.000Z` form, NOT `.to_rfc3339()`'s `+00:00` (which broke lex
    /// range comparisons against the `.000Z` literals used elsewhere).
    #[test]
    fn parse_ics_timed_no_dtend_emits_canonical_utc() {
        let ics = "BEGIN:VCALENDAR\r\n\
                   VERSION:2.0\r\n\
                   PRODID:-//test//test//EN\r\n\
                   BEGIN:VEVENT\r\n\
                   UID:no-dtend-1\r\n\
                   DTSTART:20260601T190000Z\r\n\
                   SUMMARY:Kein Ende\r\n\
                   END:VEVENT\r\n\
                   END:VCALENDAR\r\n";
        let ev = parse_ics_event(ics).expect("VEVENT must parse");
        assert!(!ev.all_day, "timed event");
        assert!(
            ev.end_at.ends_with(".000Z"),
            "end_at must be canonical .000Z, got {}",
            ev.end_at
        );
        assert!(
            !ev.end_at.contains('+'),
            "end_at must not carry a numeric offset like +00:00, got {}",
            ev.end_at
        );
        // Default end is exactly start + 1 hour.
        let start = chrono::DateTime::parse_from_rfc3339(&ev.start_at).expect("start parses");
        let end = chrono::DateTime::parse_from_rfc3339(&ev.end_at).expect("end parses");
        assert_eq!(
            end - start,
            chrono::Duration::hours(1),
            "default end must be start + 1h (start={}, end={})",
            ev.start_at,
            ev.end_at
        );
    }

    fn all_day_ics(dtstart: &str, dtend: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\n\
             VERSION:2.0\r\n\
             PRODID:-//test//test//EN\r\n\
             BEGIN:VEVENT\r\n\
             UID:all-day-{dtstart}-{dtend}\r\n\
             DTSTART;VALUE=DATE:{dtstart}\r\n\
             DTEND;VALUE=DATE:{dtend}\r\n\
             SUMMARY:Ganztaegig\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        )
    }

    /// D-13 / EVT-05: DTEND == DTSTART (all-day) must map to the start day, not
    /// to the previous day (the exclusive-end -1 day rule would make the event
    /// end before it starts and `create_event` would reject the forward).
    #[test]
    fn evt05_ics_all_day_dtend_equals_dtstart_same_day() {
        let ev = parse_ics_event(&all_day_ics("20261126", "20261126")).expect("VEVENT must parse");
        assert!(ev.all_day);
        assert_eq!(ev.start_at, "2026-11-26T00:00:00.000Z");
        assert_eq!(ev.end_at, "2026-11-26T23:59:59.000Z");
    }

    /// D-13: a blank or whitespace-only SUMMARY maps to "Kein Titel", so the
    /// imported event still passes EVT-05 validation when it is forwarded.
    #[test]
    fn evt05_ics_blank_summary_falls_back_to_kein_titel() {
        let base = all_day_ics("20261126", "20261127");
        for blank in ["SUMMARY:\r\n", "SUMMARY:   \r\n"] {
            let ics = base.replace("SUMMARY:Ganztaegig\r\n", blank);
            assert!(ics.contains(blank), "fixture must carry the blank SUMMARY");
            let ev = parse_ics_event(&ics).expect("VEVENT must parse");
            assert_eq!(ev.title, "Kein Titel", "blank SUMMARY {blank:?}");
        }
        let named = parse_ics_event(&base).expect("VEVENT must parse");
        assert_eq!(named.title, "Ganztaegig");
    }

    /// D-13: the normal exclusive DTEND keeps its -1 day mapping.
    #[test]
    fn evt05_ics_all_day_exclusive_dtend_unchanged() {
        let one_day =
            parse_ics_event(&all_day_ics("20261126", "20261127")).expect("VEVENT must parse");
        assert_eq!(one_day.start_at, "2026-11-26T00:00:00.000Z");
        assert_eq!(one_day.end_at, "2026-11-26T23:59:59.000Z");

        let two_days =
            parse_ics_event(&all_day_ics("20261126", "20261128")).expect("VEVENT must parse");
        assert_eq!(two_days.end_at, "2026-11-27T23:59:59.000Z");
    }

    /// D-07 (CAL-03): extract_uid_from_ics is the fallback identifier for
    /// deletion-detection when a raw entry does not parse into an
    /// `ICloudEvent` -- it must find the UID even in a multi-line fragment,
    /// and return `None` when no UID line is present at all.
    #[test]
    fn extract_uid_from_ics_finds_uid_line() {
        let ics = "BEGIN:VCALENDAR\r\n\
                   VERSION:2.0\r\n\
                   BEGIN:VEVENT\r\n\
                   UID:some-uid-42\r\n\
                   DTSTART:20260601T190000Z\r\n\
                   SUMMARY:Test\r\n\
                   END:VEVENT\r\n\
                   END:VCALENDAR\r\n";
        assert_eq!(extract_uid_from_ics(ics), Some("some-uid-42".to_string()));

        let no_uid = "BEGIN:VCALENDAR\r\n\
                      VERSION:2.0\r\n\
                      BEGIN:VEVENT\r\n\
                      DTSTART:20260601T190000Z\r\n\
                      SUMMARY:Kein UID\r\n\
                      END:VEVENT\r\n\
                      END:VCALENDAR\r\n";
        assert_eq!(extract_uid_from_ics(no_uid), None);
    }

    /// Ein VCALENDAR mit einem VEVENT, `uid_line` roh eingesetzt (ggf. gefaltet,
    /// parametrisiert oder klein geschrieben), `eol` als Zeilenende.
    fn vevent_with_uid_line(uid_line: &str, eol: &str) -> String {
        format!(
            "BEGIN:VCALENDAR{eol}VERSION:2.0{eol}BEGIN:VEVENT{eol}{uid_line}{eol}\
             DTSTART:20260601T190000Z{eol}DTEND:20260601T210000Z{eol}\
             SUMMARY:Test{eol}END:VEVENT{eol}END:VCALENDAR{eol}"
        )
    }

    /// VCALENDAR mit `levels` verschachtelten `X-A`-Ebenen (vor dem VEVENT) und
    /// einem gueltigen VEVENT; Tiefe = 1 + levels.
    fn deep_vevent_ics(levels: usize) -> String {
        let mut s = String::from("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n");
        for _ in 0..levels {
            s.push_str("BEGIN:X-A\r\n");
        }
        for _ in 0..levels {
            s.push_str("END:X-A\r\n");
        }
        s.push_str(
            "BEGIN:VEVENT\r\nUID:deep-1\r\nDTSTART:20260601T190000Z\r\n\
             DTEND:20260601T210000Z\r\nSUMMARY:Tief\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        s
    }

    /// SEC-02/D-09/D-11: ein zu tief verschachtelter CalDAV-Eintrag wird nicht
    /// geparst (zaehlt als uebersprungen); Tiefe 8 geht noch durch.
    #[test]
    fn ics_guard_caldav_deep_entry_skipped() {
        assert!(
            parse_ics_event(&deep_vevent_ics(7)).is_some(),
            "Positivkontrolle: Tiefe 8 parst"
        );
        assert!(
            parse_ics_event(&deep_vevent_ics(8)).is_none(),
            "Tiefe 9 muss vor dem Parse abgelehnt werden"
        );
    }

    /// SEC-02/WR-02: im Event-Pull gilt nur die REPORT-Kappe `MAX_HTTP_BODY_BYTES`.
    /// Ein Eintrag knapp ueber `MAX_ICS_ENTRY_BYTES` (1 MiB, Blocker-Limit) wird
    /// geparst; erst ein Eintrag ueber der REPORT-Kappe wird uebersprungen.
    #[test]
    fn ics_guard_caldav_oversize_entry_skipped() {
        let big = |n: usize| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:big-1\r\n\
                 DTSTART:20260601T190000Z\r\nDTEND:20260601T210000Z\r\nSUMMARY:Gross\r\n\
                 DESCRIPTION:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
                "a".repeat(n)
            )
        };
        // Positivkontrolle: deutlich unter dem Limit parst.
        assert!(parse_ics_event(&big(1000)).is_some());
        // WR-02: knapp ueber 1 MiB ist im Event-Pull erlaubt.
        let blocker_limit = crate::ics_guard::MAX_ICS_ENTRY_BYTES;
        let over_blocker_limit = big(blocker_limit);
        assert!(over_blocker_limit.len() > blocker_limit);
        assert!(
            parse_ics_event(&over_blocker_limit).is_some(),
            "Event-Eintrag ueber 1 MiB muss geparst werden (nur Blocker-Limit)"
        );
        // Ueber der REPORT-Kappe wird uebersprungen.
        let over = big(MAX_HTTP_BODY_BYTES);
        assert!(over.len() > MAX_HTTP_BODY_BYTES);
        assert!(
            parse_ics_event(&over).is_none(),
            "Eintrag ueber MAX_HTTP_BODY_BYTES muss uebersprungen werden"
        );
    }

    /// SEC-05/D-12: die UID kommt aus entfaltetem Text (CRLF-, LF-, Tab-Faltung),
    /// `UID;PARAM=..:` und Kleinschreibung zaehlen, `X-...UID` nicht.
    #[test]
    fn uid_unfold_extract_variants() {
        let crlf = vevent_with_uid_line("UID:abc-123\r\n def-456", "\r\n");
        assert_eq!(extract_uid_from_ics(&crlf), Some("abc-123def-456".into()));

        let lf = vevent_with_uid_line("UID:abc-123\n def-456", "\n");
        assert_eq!(extract_uid_from_ics(&lf), Some("abc-123def-456".into()));

        let tab = vevent_with_uid_line("UID:abc-123\r\n\tdef-456", "\r\n");
        assert_eq!(extract_uid_from_ics(&tab), Some("abc-123def-456".into()));

        let param = vevent_with_uid_line("UID;X-FOO=bar:abc", "\r\n");
        assert_eq!(extract_uid_from_ics(&param), Some("abc".into()));

        let lower = vevent_with_uid_line("uid:abc", "\r\n");
        assert_eq!(extract_uid_from_ics(&lower), Some("abc".into()));

        let x_prop = vevent_with_uid_line("X-ALT-UID:zzz\r\nUID:abc", "\r\n");
        assert_eq!(extract_uid_from_ics(&x_prop), Some("abc".into()));

        let none = vevent_with_uid_line("X-ALT-UID:zzz", "\r\n");
        assert_eq!(extract_uid_from_ics(&none), None);
    }

    /// SEC-05 Konsistenz-Pin: wo `parse_ics_event` ein Event liefert, ist die
    /// fuer die Loesch-Buchhaltung gelesene UID dieselbe wie die des Events.
    #[test]
    fn uid_unfold_consistency_pin() {
        let variants = [
            ("UID:plain-1", "\r\n"),
            ("UID:abc-123\r\n def-456", "\r\n"),
            ("UID:abc-123\n def-456", "\n"),
            ("UID:abc-123\r\n\tdef-456", "\r\n"),
            ("UID;X-FOO=bar:param-1", "\r\n"),
            ("UID;X-FOO=bar:abc-123\r\n def-456", "\r\n"),
        ];
        for (uid_line, eol) in variants {
            let ics = vevent_with_uid_line(uid_line, eol);
            let ev = parse_ics_event(&ics)
                .unwrap_or_else(|| panic!("Variante muss parsen: {uid_line:?}"));
            assert_eq!(
                extract_uid_from_ics(&ics),
                Some(ev.uid),
                "UID-Auslesen muss mit dem geparsten Event uebereinstimmen: {uid_line:?}"
            );
        }
    }

    // -- SEC-01/D-03: Discovery-Bindung und resolve_url ---------------------

    #[test]
    fn sec01_discovery_rejects_disguised_hosts() {
        let anchor = "https://caldav.icloud.com/";
        // reqwest verbindet bei jeder dieser Adressen mit evil.example.
        for candidate in [
            "https://caldav.icloud.com:x@evil.example/",
            "https://evil.example#.icloud.com/",
            "https://evil.example?.icloud.com/",
            "https://evil.example\\.icloud.com/",
        ] {
            assert!(
                validate_discovered_url(anchor, candidate).is_err(),
                "{candidate} muss abgelehnt werden"
            );
        }
        for candidate in [
            "https://p34-caldav.icloud.com:443/x",
            "https://P34-CALDAV.ICLOUD.COM/x",
        ] {
            assert_eq!(
                validate_discovered_url(anchor, candidate),
                Ok(()),
                "{candidate}"
            );
        }
    }

    #[test]
    fn sec01_resolve_url_keeps_text() {
        // Gespeicherte hrefs werden als Text verglichen: kein Zeichen darf sich
        // ändern, auch nicht ein ausgeschriebener Standardport.
        let base = "https://host.example:443/dav/";
        for path in ["/cal/", "cal/"] {
            assert_eq!(
                resolve_url(base, path),
                Ok("https://host.example:443/cal/".to_string()),
                "{path}"
            );
        }
        for absolute in [
            "https://host.example:443/cal/",
            "https://host.example/cal/a%2Fb.ics",
            "https://Host.EXAMPLE/Cal/",
        ] {
            assert_eq!(resolve_url(base, absolute), Ok(absolute.to_string()));
        }
        assert_eq!(
            resolve_url("https://Host.Example:443?x=1", "/cal/"),
            Ok("https://Host.Example:443/cal/".to_string())
        );
        // Die Tests der Commands nutzen eine http-Basis.
        assert_eq!(
            resolve_url("http://127.0.0.1:8080/dav/", "/cal/"),
            Ok("http://127.0.0.1:8080/cal/".to_string())
        );
    }

    #[test]
    fn sec01_resolve_url_rejects_garbage() {
        let base = "https://host.example/dav/";
        for path in [
            "http://host.example/cal/",
            "https://[]/x",
            "https://a b/x",
            "https://host.example:port/x",
        ] {
            assert!(
                resolve_url(base, path).is_err(),
                "{path} muss abgelehnt werden"
            );
        }
        for (base, path) in [
            ("https://", "/x"),
            // Der Parser läse hier auf beiden Seiten den Host `dav`.
            ("https:///dav/", "/dav/x"),
            ("kein-schema", "/x"),
        ] {
            assert!(
                resolve_url(base, path).is_err(),
                "{base} + {path} muss abgelehnt werden"
            );
        }
    }

    #[test]
    fn host_of_extracts_plain_host() {
        assert_eq!(
            host_of("https://caldav.icloud.com/foo"),
            Some("caldav.icloud.com".to_string())
        );
    }

    #[test]
    fn host_of_strips_port() {
        assert_eq!(
            host_of("https://p34-caldav.icloud.com:443/12345/calendars/"),
            Some("p34-caldav.icloud.com".to_string())
        );
    }

    #[test]
    fn host_of_handles_http_scheme() {
        assert_eq!(host_of("http://attacker/"), Some("attacker".to_string()));
    }

    #[test]
    fn host_of_rejects_relative() {
        assert_eq!(host_of("/relative/path"), None);
    }

    #[test]
    fn host_of_ipv6_strips_brackets_and_port() {
        // L08: IPv6 literal authority is "[ipv6]" or "[ipv6]:port".
        assert_eq!(host_of("https://[::1]/dav"), Some("::1".to_string()));
        assert_eq!(
            host_of("https://[2001:db8::1]:8443/dav"),
            Some("2001:db8::1".to_string())
        );
        // Empty brackets must not produce a phantom host.
        assert_eq!(host_of("https://[]/x"), None);
    }

    #[test]
    fn registrable_domain_treats_ip_literals_as_whole() {
        // L08: IPv4 + IPv6 literals must not be label-split.
        assert_eq!(registrable_domain("192.168.0.1"), "192.168.0.1");
        assert_eq!(registrable_domain("::1"), "::1");
        assert_eq!(registrable_domain("2001:DB8::1"), "2001:db8::1");
    }

    #[test]
    fn validate_discovered_url_accepts_matching_ipv6_anchor() {
        // L08: self-hosted IPv6 CalDAV: same IPv6 literal on both sides must PASS.
        assert!(
            validate_discovered_url("https://[2001:db8::1]/", "https://[2001:db8::1]/dav").is_ok()
        );
    }

    #[test]
    fn validate_discovered_url_rejects_different_ipv6_anchor() {
        // L08: different IPv6 literals must be rejected (defense against SSRF).
        let err = validate_discovered_url("https://[2001:db8::1]/", "https://[2001:db8::2]/dav");
        assert!(err.is_err());
    }

    #[test]
    fn discover_rejects_non_https_url() {
        // H-5: discover() must refuse to send Basic-Auth credentials over a
        // non-HTTPS URL, returning Err BEFORE any network request is made.
        for bad in ["http://attacker.example/", "ftp://x/", "caldav.icloud.com"] {
            let client = build_caldav_client(CredentialScope::Discovery {
                entered_url: bad.to_string(),
                user_confirmed: true,
            })
            .expect("client");
            let result = tauri::async_runtime::block_on(discover(&client, bad, "user", "app-pw"));
            assert!(result.is_err(), "non-https url {:?} must be rejected", bad);
            assert!(
                result.unwrap_err().contains("HTTPS"),
                "error should mention HTTPS for {:?}",
                bad
            );
        }
    }

    #[test]
    fn registrable_domain_reduces_to_two_labels() {
        assert_eq!(registrable_domain("caldav.icloud.com"), "icloud.com");
        assert_eq!(registrable_domain("p34-caldav.icloud.com"), "icloud.com");
    }

    #[test]
    fn registrable_domain_single_label_unchanged() {
        assert_eq!(registrable_domain("localhost"), "localhost");
    }

    #[test]
    fn validate_accepts_legit_icloud_partition_host() {
        // caldav.icloud.com (anchor) → pNN-caldav.icloud.com:443 (home) must PASS.
        assert!(validate_discovered_url(
            "https://caldav.icloud.com",
            "https://p34-caldav.icloud.com:443/12345/calendars/"
        )
        .is_ok());
    }

    #[test]
    fn validate_accepts_same_host_self_hosted() {
        assert!(
            validate_discovered_url("https://dav.example.org", "https://dav.example.org/cal/")
                .is_ok()
        );
    }

    #[test]
    fn validate_rejects_attacker_off_domain() {
        assert!(
            validate_discovered_url("https://caldav.icloud.com", "https://evil.example/").is_err()
        );
    }

    #[test]
    fn validate_rejects_http_downgrade() {
        assert!(
            validate_discovered_url("https://caldav.icloud.com", "http://caldav.icloud.com/")
                .is_err()
        );
    }

    #[test]
    fn validate_rejects_suffix_confusion() {
        // icloud.com.attacker.net registrable domain is attacker.net, not icloud.com.
        assert!(validate_discovered_url(
            "https://caldav.icloud.com",
            "https://icloud.com.attacker.net/"
        )
        .is_err());
    }

    #[test]
    fn validate_is_case_insensitive_for_host() {
        // Hostnames are case-insensitive (RFC 4343): an uppercase/mixed-case host
        // must still match its anchor, but an uppercase attacker domain is rejected.
        assert!(validate_discovered_url(
            "https://caldav.icloud.com",
            "https://CALDAV.ICLOUD.COM/12345/calendars/"
        )
        .is_ok());
        assert!(
            validate_discovered_url("https://caldav.icloud.com", "https://EVIL.EXAMPLE/").is_err()
        );
    }

    // -- SEC-06 / D-04: erlaubter Bereich ------------------------------------

    #[test]
    fn sec06_scope_matrix() {
        let discovery = CredentialScope::Discovery {
            entered_url: "https://caldav.icloud.com".to_string(),
            user_confirmed: false,
        };
        let home = CredentialScope::Home {
            server_url: "https://p34-caldav.icloud.com/1/".to_string(),
        };
        let table: [(&CredentialScope, &str, bool); 11] = [
            (&discovery, "https://p34-caldav.icloud.com/x", true),
            (&discovery, "https://evil.example/", false),
            (&discovery, "http://caldav.icloud.com/", false),
            (&home, "https://p34-caldav.icloud.com/1/x.ics", true),
            (&home, "https://p34-caldav.icloud.com:443/1/x.ics", true),
            (&home, "https://P34-CALDAV.ICLOUD.COM/1/x.ics", true),
            (&home, "https://p35-caldav.icloud.com/1/x.ics", false),
            (&home, "https://p34-caldav.icloud.com:8443/1/x.ics", false),
            (&home, "http://p34-caldav.icloud.com/1/x.ics", false),
            (
                &home,
                "https://p34-caldav.icloud.com@evil.example/1/x.ics",
                false,
            ),
            (&home, "/1/x.ics", false),
        ];
        for (scope, url, allowed) in table {
            assert_eq!(scope.check(url).is_ok(), allowed, "{url}");
        }
    }

    #[test]
    fn sec06_trailing_dot_does_not_widen_discovery() {
        // Mit Punkt am Ende zerfiel der Host in `com` und einen leeren Teil:
        // Jeder andere `*.com.` galt als dieselbe Domain.
        let anchor = "https://caldav.icloud.com./";
        for candidate in ["https://evil.com./", "https://evil.com/"] {
            assert!(
                validate_discovered_url(anchor, candidate).is_err(),
                "{candidate} muss abgelehnt werden"
            );
        }
        for candidate in [
            "https://p34-caldav.icloud.com/",
            "https://p34-caldav.icloud.com./",
        ] {
            assert_eq!(
                validate_discovered_url(anchor, candidate),
                Ok(()),
                "{candidate}"
            );
        }
    }

    /// D-06. Schwächerer Nachweis: ein Ziel, das Pakete verwirft, ist lokal
    /// nicht verlässlich herstellbar, deshalb wird nur der Quelltext des
    /// Builders geprüft.
    #[test]
    fn sec06_client_has_connect_timeout() {
        let src = include_str!("client.rs");
        let start = src.find("pub fn build_caldav_client(").expect("builder");
        let rest = &src[start..];
        let end = rest.find("Ok(CalDavClient").expect("end of builder");
        let body: String = rest[..end].split_whitespace().collect();
        for needed in [
            ".connect_timeout(std::time::Duration::from_secs(10))",
            ".timeout(std::time::Duration::from_secs(30))",
            ".redirect(reqwest::redirect::Policy::none())",
        ] {
            assert!(body.contains(needed), "{needed} fehlt im Builder");
        }
    }

    /// SEC-08 / D-14: Die Meldungen behalten den Servertext, im Log bleibt nur
    /// der Status.
    #[test]
    fn sec08_caldav_error_texts_are_cut() {
        let body = "Geheimer Gig an geheim@example.org";
        for (message, status) in [
            (
                format_request_error("500 Internal Server Error", body),
                "CalDAV-Fehler 500",
            ),
            (
                format_put_error("405 Method Not Allowed", body),
                "CalDAV PUT-Fehler 405",
            ),
            (
                format_delete_error("403 Forbidden", body),
                "CalDAV DELETE-Fehler 403",
            ),
        ] {
            assert!(message.contains(body), "{message}");
            let logged = crate::logging::redact(&format!("Event 3: {message}"));
            assert!(logged.starts_with("Event 3: "), "{logged}");
            assert!(logged.contains(status), "{logged}");
            assert!(!logged.contains("Geheim"), "{logged}");
            assert!(!logged.contains("geheim"), "{logged}");
        }
    }
}

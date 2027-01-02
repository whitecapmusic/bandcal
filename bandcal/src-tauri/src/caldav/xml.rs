//! CalDAV XML request templates and response parsers.
//!
//! Uses `quick_xml::Reader` event-based parsing (not serde) for robustness
//! with CalDAV's multiple XML namespaces (DAV:, caldav:, calendarserver:, apple:).

use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::{BytesRef, Event};
use quick_xml::Reader;

use super::types::CalendarInfo;

// ---------------------------------------------------------------------------
// XML Request Body Constants
// ---------------------------------------------------------------------------

/// PROPFIND to discover the current-user-principal (Step 1 of iCloud discovery).
pub const PROPFIND_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:current-user-principal/>
  </d:prop>
</d:propfind>"#;

/// PROPFIND to discover the calendar-home-set from the principal (Step 2).
pub const PROPFIND_CALENDAR_HOME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:prop>
    <c:calendar-home-set/>
  </d:prop>
</d:propfind>"#;

/// PROPFIND to list all calendars under the calendar-home URL (Step 3).
pub const PROPFIND_LIST_CALENDARS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"
            xmlns:cs="http://calendarserver.org/ns/"
            xmlns:apple="http://apple.com/ns/ical/">
  <d:prop>
    <d:resourcetype/>
    <d:displayname/>
    <cs:getctag/>
    <c:supported-calendar-component-set/>
    <apple:calendar-color/>
  </d:prop>
</d:propfind>"#;

/// PROPFIND (Depth 0) asking a single calendar collection only for its CTag
/// (CAL-05). One tiny request instead of a 1-year REPORT.
pub const PROPFIND_CTAG: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/">
  <d:prop>
    <cs:getctag/>
  </d:prop>
</d:propfind>"#;

/// Build a REPORT request body with a calendar-query + time-range filter (Step 4).
///
/// `start_utc` and `end_utc` must be in CalDAV format: `YYYYMMDDTHHMMSSZ`
/// (e.g., `20260201T000000Z`).
pub fn build_calendar_query(start_utc: &str, end_utc: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-query xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:d="DAV:">
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
  <c:filter>
    <c:comp-filter name="VCALENDAR">
      <c:comp-filter name="VEVENT">
        <c:time-range start="{}" end="{}"/>
      </c:comp-filter>
    </c:comp-filter>
  </c:filter>
</c:calendar-query>"#,
        start_utc, end_utc
    )
}

/// REPORT-Body, der genau eine Ressource ueber ihre Adresse abfragt
/// (`calendar-multiget`), unabhaengig von jedem Zeitraum.
pub fn build_calendar_multiget(href: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<c:calendar-multiget xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:d="DAV:">
  <d:prop>
    <d:getetag/>
    <c:calendar-data/>
  </d:prop>
  <d:href>{}</d:href>
</c:calendar-multiget>"#,
        quick_xml::escape::escape(href)
    )
}

// ---------------------------------------------------------------------------
// XML Response Parsers (event-based, namespace-agnostic)
// ---------------------------------------------------------------------------

/// Parse the current-user-principal href from a PROPFIND response.
///
/// Looks for the `<href>` element inside `<current-user-principal>`.
/// Returns the href text content (e.g., `/12345/principal/`).
pub fn parse_principal(xml: &str) -> Result<String, String> {
    let mut reader = Reader::from_str(xml);
    let mut in_principal = false;
    let mut in_href = false;
    let mut href_buf = String::new();
    let mut result: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                if local == "current-user-principal" {
                    in_principal = true;
                } else if local == "href" && in_principal {
                    in_href = true;
                    href_buf.clear();
                }
            }
            Ok(Event::Empty(e)) => {
                if local_name(&e) == "current-user-principal" {
                    in_principal = true;
                }
            }
            // quick-xml >= 0.38 delivers entity references (`&amp;`, `&#13;`)
            // as separate `GeneralRef` events between `Text` events, so the
            // href text has to be accumulated until the closing tag.
            Ok(Event::Text(e)) if in_href => href_buf.push_str(&e.into_inner()),
            Ok(Event::GeneralRef(r)) if in_href => push_ref(&mut href_buf, &r),
            Ok(Event::CData(e)) if in_href => href_buf.push_str(&e.into_inner()),
            Ok(Event::End(e)) => {
                let local = local_name_end(&e);
                if local == "current-user-principal" {
                    in_principal = false;
                } else if local == "href" {
                    if in_href && !href_buf.is_empty() {
                        result = Some(std::mem::take(&mut href_buf));
                    }
                    in_href = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML-Fehler beim Parsen des Principal: {}", e)),
            _ => {}
        }
    }

    result.ok_or_else(|| "current-user-principal href nicht gefunden".to_string())
}

/// Parse the calendar-home-set href from a PROPFIND response.
///
/// iCloud returns the FULL URL (including partition host like `p34-caldav.icloud.com`)
/// inside `<calendar-home-set><href>`. This URL must be stored and used directly
/// for all subsequent requests (Pitfall 1: partition server routing).
pub fn parse_calendar_home(xml: &str) -> Result<String, String> {
    let mut reader = Reader::from_str(xml);
    let mut in_home_set = false;
    let mut in_href = false;
    let mut href_buf = String::new();
    let mut result: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                if local == "calendar-home-set" {
                    in_home_set = true;
                } else if local == "href" && in_home_set {
                    in_href = true;
                    href_buf.clear();
                }
            }
            Ok(Event::Empty(e)) => {
                if local_name(&e) == "calendar-home-set" {
                    in_home_set = true;
                }
            }
            // See parse_principal: entity references arrive as GeneralRef events.
            Ok(Event::Text(e)) if in_href => href_buf.push_str(&e.into_inner()),
            Ok(Event::GeneralRef(r)) if in_href => push_ref(&mut href_buf, &r),
            Ok(Event::CData(e)) if in_href => href_buf.push_str(&e.into_inner()),
            Ok(Event::End(e)) => {
                let local = local_name_end(&e);
                if local == "calendar-home-set" {
                    in_home_set = false;
                } else if local == "href" {
                    if in_href && !href_buf.is_empty() {
                        result = Some(std::mem::take(&mut href_buf));
                    }
                    in_href = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML-Fehler beim Parsen der Calendar-Home: {}", e)),
            _ => {}
        }
    }

    result.ok_or_else(|| "calendar-home-set href nicht gefunden".to_string())
}

/// Parse the calendar list from a PROPFIND Depth:1 multistatus response.
///
/// Returns ALL calendar collections with `supports_vevent` as metadata.
/// Frontend decides per use-case which calendars to show (event picker
/// filters by `supports_vevent`, blocker picker shows all).
/// Uses "Unbenannter Kalender" as fallback for missing displayname.
pub fn parse_calendar_list(xml: &str) -> Vec<CalendarInfo> {
    let mut reader = Reader::from_str(xml);
    let mut calendars = Vec::new();

    // Per-response tracking
    let mut in_response = false;
    let mut current_href = String::new();
    let mut current_name = String::new();
    let mut supports_vevent = false;
    let mut color: Option<String> = None;
    let mut ctag: Option<String> = None;
    let mut is_calendar = false;
    let mut current_tag = String::new();
    // Text of the current element, assembled from Text + GeneralRef events.
    let mut text_buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                current_tag = local.clone();
                text_buf.clear();
                if local == "response" {
                    in_response = true;
                    current_href.clear();
                    current_name.clear();
                    supports_vevent = false;
                    color = None;
                    ctag = None;
                    is_calendar = false;
                }
                // Detect <calendar/> inside <resourcetype> to confirm it's a calendar collection
                if local == "calendar" {
                    is_calendar = true;
                }
            }
            Ok(Event::Empty(e)) => {
                let local = local_name(&e);
                // <calendar/> as self-closing tag inside <resourcetype>
                if local == "calendar" {
                    is_calendar = true;
                }
                // <comp name="VEVENT"/> inside <supported-calendar-component-set>
                if local == "comp" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "name" && attr.value.as_ref() == "VEVENT" {
                            supports_vevent = true;
                        }
                    }
                }
            }
            Ok(Event::Text(e)) if in_response => text_buf.push_str(&e.into_inner()),
            Ok(Event::GeneralRef(r)) if in_response => push_ref(&mut text_buf, &r),
            Ok(Event::CData(e)) if in_response => text_buf.push_str(&e.into_inner()),
            Ok(Event::End(e)) => {
                if in_response {
                    let text = text_buf.trim().to_string();
                    match current_tag.as_str() {
                        "href" => current_href = text,
                        "displayname" => current_name = text,
                        "calendar-color" => color = Some(text),
                        "getctag" => ctag = Some(text),
                        _ => {}
                    }
                }
                text_buf.clear();
                current_tag.clear();
                let local = local_name_end(&e);
                if local == "response" && in_response {
                    // Include all calendar collections (supports_vevent is metadata for frontend)
                    if is_calendar && !current_href.is_empty() {
                        calendars.push(CalendarInfo {
                            href: current_href.clone(),
                            display_name: if current_name.trim().is_empty() {
                                "Unbenannter Kalender".to_string()
                            } else {
                                current_name.clone()
                            },
                            supports_vevent,
                            color: color.clone(),
                            ctag: ctag.clone(),
                        });
                    }
                    in_response = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                // SEC-08 / D-14: Der Parserfehler kann Antworttext zitieren.
                log::error!(
                    "XML-Fehler in der Kalenderliste an Byte {}",
                    reader.error_position()
                );
                break;
            }
            _ => {}
        }
    }

    calendars
}

/// Extract the CTag (`getctag`, any namespace prefix) from a Depth-0 PROPFIND
/// multistatus (CAL-05).
///
/// Returns `None` when the property is absent, empty, only present in a
/// non-2xx `propstat` (e.g. a `404 Not Found` block) or the XML is broken --
/// the caller then never short-circuits (a missing CTag must always lead to the
/// full REPORT). The value is trimmed; the first non-empty 2xx value wins.
pub fn parse_ctag(xml: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut in_propstat = false;
    let mut propstat_ctag = String::new();
    let mut propstat_status = String::new();
    let mut current_tag = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                if local == "propstat" {
                    in_propstat = true;
                    propstat_ctag.clear();
                    propstat_status.clear();
                }
                current_tag = local;
            }
            Ok(Event::Text(e)) if in_propstat => match current_tag.as_str() {
                "getctag" => propstat_ctag.push_str(&e.into_inner()),
                "status" => propstat_status.push_str(&e.into_inner()),
                _ => {}
            },
            Ok(Event::GeneralRef(r)) if in_propstat => match current_tag.as_str() {
                "getctag" => push_ref(&mut propstat_ctag, &r),
                "status" => push_ref(&mut propstat_status, &r),
                _ => {}
            },
            Ok(Event::End(e)) => {
                current_tag.clear();
                if local_name_end(&e) == "propstat" && in_propstat {
                    in_propstat = false;
                    // "HTTP/1.1 200 OK": the status code is the second token.
                    // A missing status is tolerated, a non-2xx one is not.
                    let status_ok = propstat_status.trim().is_empty()
                        || propstat_status
                            .split_whitespace()
                            .nth(1)
                            .is_some_and(|code| code.starts_with('2'));
                    let value = propstat_ctag.trim();
                    if status_ok && !value.is_empty() {
                        return Some(value.to_string());
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    None
}

/// Ergebnis von [`parse_calendar_events`].
#[derive(Debug)]
pub struct ParsedReport {
    /// `(href, etag, calendar_data)` je Eintrag mit Kalenderdaten.
    pub events: Vec<(String, String, String)>,
    /// D-24: Eintraege, die keine Kalenderdaten geliefert haben, gekuerzte
    /// Antworten (507) eingeschlossen. Groesser als 0 heisst: aus dem Fehlen
    /// eines Termins darf in diesem Lauf nichts geschlossen werden.
    pub empty_count: usize,
    /// Adressen, deren Status direkt unter `<response>` 404 oder 410 ist. Nur
    /// bei `calendar-multiget` heisst das "nicht vorhanden" (RFC 4918); sie
    /// zaehlen unveraendert auch in `empty_count`.
    pub missing_hrefs: Vec<String>,
}

/// Parse calendar event data from a REPORT multistatus response.
///
/// `calendar_url` ist der abgefragte Kalender: `calendar_data` enthaelt den
/// vollen VCALENDAR/VEVENT-Text. Ein `response` ohne Daten zaehlt als leer,
/// auch mit Status 404 direkt darunter: "nicht vorhanden" bedeutet er laut
/// RFC 4918 nur bei multiget/sync-collection (dafuer `missing_hrefs`), nicht
/// bei calendar-query. Nicht gezaehlt wird der Kalenderordner selbst, ausser bei
/// 507 (Antwort gekuerzt).
///
/// Per RFC 4918 each `<response>` can carry several `<propstat>` blocks, each
/// with its own `<status>` (e.g. a `200 OK` block holding the data and a
/// separate `404 Not Found` block for props the server lacks). `getetag` and
/// `calendar-data` are therefore only honoured from a 2xx propstat — values in
/// a non-2xx block are ignored (M-1). A hard XML parse error is propagated as
/// `Err` so the caller can surface "CalDAV-XML kaputt" instead of silently
/// seeing an empty calendar (M-2).
pub fn parse_calendar_events(xml: &str, calendar_url: &str) -> Result<ParsedReport, String> {
    let mut reader = Reader::from_str(xml);
    let mut events = Vec::new();
    let mut missing_hrefs = Vec::new();
    let mut empty_count = 0usize;
    // Offene Elemente: am Ende groesser 0 = Antwort mitten im XML abgebrochen.
    let mut depth = 0usize;

    let mut in_response = false;
    let mut in_propstat = false;
    // Response-scoped: href is a direct child of <response>; etag/data are the
    // values committed from the 2xx propstat block(s).
    let mut current_href = String::new();
    let mut current_etag = String::new();
    let mut current_data = String::new();
    // Per-propstat buffers, committed to current_* only on a 2xx <status>.
    let mut propstat_etag = String::new();
    let mut propstat_data = String::new();
    let mut propstat_status = String::new();
    // Status direkt unter <response> und "507 irgendwo in diesem <response>".
    let mut response_status = String::new();
    let mut truncated = false;
    let mut current_tag = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                depth += 1;
                let local = local_name(&e);
                current_tag = local.clone();
                match local.as_str() {
                    "response" => {
                        in_response = true;
                        current_href.clear();
                        current_etag.clear();
                        current_data.clear();
                        response_status.clear();
                        truncated = false;
                    }
                    "propstat" => {
                        in_propstat = true;
                        propstat_etag.clear();
                        propstat_data.clear();
                        propstat_status.clear();
                    }
                    _ => {}
                }
            }
            // Entity references (`&amp;`, `&lt;`, `&#13;`) arrive as separate
            // `GeneralRef` events since quick-xml 0.38. Every value is therefore
            // accumulated raw across Text/GeneralRef/CData events and trimmed only
            // when it is committed (per-piece trimming would eat the spaces around
            // an entity, e.g. "A &amp; B").
            Ok(Event::Text(e)) if in_response => {
                let text = e.into_inner();
                match current_tag.as_str() {
                    "href" => current_href.push_str(&text),
                    "getetag" if in_propstat => propstat_etag.push_str(&text),
                    "calendar-data" if in_propstat => propstat_data.push_str(&text),
                    "status" if in_propstat => propstat_status.push_str(&text),
                    "status" => response_status.push_str(&text),
                    _ => {}
                }
            }
            Ok(Event::GeneralRef(r)) if in_response => match current_tag.as_str() {
                "href" => push_ref(&mut current_href, &r),
                "getetag" if in_propstat => push_ref(&mut propstat_etag, &r),
                "calendar-data" if in_propstat => push_ref(&mut propstat_data, &r),
                "status" if in_propstat => push_ref(&mut propstat_status, &r),
                _ => {}
            },
            Ok(Event::CData(e)) if in_response => {
                let text = e.into_inner();
                match current_tag.as_str() {
                    "href" => current_href.push_str(&text),
                    "getetag" if in_propstat => propstat_etag.push_str(&text),
                    "calendar-data" if in_propstat => propstat_data.push_str(&text),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                depth = depth.saturating_sub(1);
                current_tag.clear();
                let local = local_name_end(&e);
                match local.as_str() {
                    "propstat" if in_propstat => {
                        // Commit prop values only from a successful propstat. An
                        // empty status is treated as OK to stay robust against
                        // servers that omit it (standard responses always set it).
                        let status = propstat_status.trim();
                        let ok = status.is_empty() || status.contains("200");
                        if ok {
                            current_etag.push_str(propstat_etag.trim());
                            current_data.push_str(&propstat_data);
                        }
                        truncated |= is_insufficient_storage(status);
                        in_propstat = false;
                    }
                    "response" if in_response => {
                        current_href = current_href.trim().to_string();
                        log::debug!(
                            "CalDAV XML Response: etag_len={}, data_len={}",
                            current_etag.len(),
                            current_data.len()
                        );
                        let usable = !current_href.is_empty() && !current_data.trim().is_empty();
                        if usable {
                            events.push((
                                current_href.clone(),
                                current_etag.clone(),
                                current_data.clone(),
                            ));
                        }
                        if truncated
                            || is_insufficient_storage(&response_status)
                            || (!usable && !is_calendar_itself(calendar_url, &current_href))
                        {
                            empty_count += 1;
                        }
                        if is_missing(&response_status) && !current_href.is_empty() {
                            missing_hrefs.push(current_href.clone());
                        }
                        in_response = false;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                log::error!(
                    "XML-Fehler in den Kalendereintraegen an Byte {}",
                    reader.error_position()
                );
                return Err(format!("CalDAV-XML konnte nicht geparst werden: {}", e));
            }
            _ => {}
        }
    }

    if depth > 0 {
        empty_count += 1;
    }
    if empty_count > 0 {
        log::warn!(
            "CalDAV XML: {} Eintraege ohne Kalenderdaten oder Antwort unvollstaendig",
            empty_count
        );
    }

    Ok(ParsedReport {
        events,
        empty_count,
        missing_hrefs,
    })
}

/// "HTTP/1.1 404 Not Found" oder "410 Gone".
fn is_missing(status_line: &str) -> bool {
    matches!(
        status_line.split_whitespace().nth(1),
        Some("404") | Some("410")
    )
}

/// "HTTP/1.1 507 Insufficient Storage": der Server hat die Antwort gekuerzt.
fn is_insufficient_storage(status_line: &str) -> bool {
    status_line.split_whitespace().nth(1) == Some("507")
}

/// Meint `href` den abgefragten Kalenderordner selbst? Verglichen werden nur die
/// Pfade: absolute und relative hrefs, mit und ohne Schlussstrich,
/// Prozentkodierung egal. Im Zweifel `false` (der Eintrag zaehlt dann).
fn is_calendar_itself(calendar_url: &str, href: &str) -> bool {
    same_resource(calendar_url, calendar_url, href)
}

/// Meinen zwei Adressen, beide gegen `base_url` aufgeloest, dieselbe Ressource?
/// Vergleich wie bei [`is_calendar_itself`], im Zweifel `false`.
pub(crate) fn same_resource(base_url: &str, first: &str, second: &str) -> bool {
    // Ein leerer href loeste sich sonst zur Basis selbst auf.
    if first.is_empty() || second.is_empty() {
        return false;
    }
    let Ok(base) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let (Ok(first), Ok(second)) = (base.join(first), base.join(second)) else {
        return false;
    };
    comparable_path(first.path()) == comparable_path(second.path())
}

/// Pfad in Vergleichsform: Prozentkodierung aufgeloest, ohne Schlussstrich.
fn comparable_path(path: &str) -> Vec<u8> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let decoded = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match decoded {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    while out.last() == Some(&b'/') {
        out.pop();
    }
    out
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the local name from a start/empty element, stripping any namespace prefix.
fn local_name<'a>(e: &'a quick_xml::events::BytesStart<'a>) -> String {
    e.local_name().as_ref().to_string()
}

/// Extract the local name from an end element, stripping any namespace prefix.
fn local_name_end<'a>(e: &'a quick_xml::events::BytesEnd<'a>) -> String {
    e.local_name().as_ref().to_string()
}

/// Append the replacement text of an entity reference (`Event::GeneralRef`) to `buf`.
///
/// quick-xml >= 0.38 no longer resolves entities inside `Event::Text`; they come
/// as their own events (`&amp;` -> `GeneralRef("amp")`, `&#13;` -> `GeneralRef("#13")`).
/// Callers must feed every `GeneralRef` through here, otherwise entities vanish
/// silently from hrefs, display names and calendar-data.
///
/// Handles the five predefined XML entities and numeric (decimal/hex) character
/// references. Anything else (unknown named entity, invalid char ref) is kept as
/// its literal `&name;` text and logged, instead of being dropped without trace.
fn push_ref(buf: &mut String, entity: &BytesRef<'_>) {
    match entity.resolve_char_ref() {
        Ok(Some(c)) => buf.push(c),
        Ok(None) => match resolve_predefined_entity(entity) {
            Some(replacement) => buf.push_str(replacement),
            None => {
                log::warn!(
                    "CalDAV XML: unbekannte Entity-Referenz ({} Bytes)",
                    entity.len()
                );
                buf.push('&');
                buf.push_str(entity);
                buf.push(';');
            }
        },
        Err(_) => {
            log::warn!(
                "CalDAV XML: ungueltige Zeichenreferenz ({} Bytes)",
                entity.len()
            );
            buf.push('&');
            buf.push_str(entity);
            buf.push(';');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAL: &str = "https://caldav.example.com/123/calendars/band%40x/";

    /// D-24: jede Schreibweise des Kalenderordners, aber keine seiner Ressourcen.
    #[test]
    fn d24_calendar_itself_is_recognised_in_any_spelling() {
        for href in [
            "/123/calendars/band%40x/",
            "/123/calendars/band%40x",
            "/123/calendars/band@x/",
            "/123/calendars/%62and%40x",
            "https://caldav.example.com/123/calendars/band@x/",
            "https://p01-caldav.example.com:443/123/calendars/band%40x",
        ] {
            assert!(is_calendar_itself(CAL, href), "{href}");
        }
        for href in [
            "",
            "/123/calendars/",
            "/123/calendars/band@x/a.ics",
            "/123/calendars/band@x2/",
            "/123/calendars/Band@x/",
        ] {
            assert!(!is_calendar_itself(CAL, href), "{href}");
        }
    }

    /// D-24: eine mitten im XML abgebrochene Antwort ist nicht vollstaendig.
    #[test]
    fn d24_unterminated_multistatus_counts_as_incomplete() {
        let xml = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/a.ics</d:href>"#;
        let report = parse_calendar_events(xml, CAL).expect("quick-xml meldet hier keinen Fehler");
        assert!(report.events.is_empty());
        assert_eq!(report.empty_count, 1);

        let complete = r#"<d:multistatus xmlns:d="DAV:"></d:multistatus>"#;
        assert_eq!(parse_calendar_events(complete, CAL).unwrap().empty_count, 0);
    }

    #[test]
    fn multiget_reports_missing_address() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/cal/weg.ics</d:href>
    <d:status>HTTP/1.1 404 Not Found</d:status>
  </d:response>
  <d:response>
    <d:href>/cal/halb.ics</d:href>
    <d:propstat>
      <d:prop><d:getetag/></d:prop>
      <d:status>HTTP/1.1 404 Not Found</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let report = parse_calendar_events(xml, CAL).expect("valid XML must parse");
        assert_eq!(report.missing_hrefs, vec!["/cal/weg.ics".to_string()]);
        assert_eq!(report.empty_count, 2, "zaehlt weiter wie bisher");
    }

    #[test]
    fn multiget_body_escapes_address() {
        let body = build_calendar_multiget("/cal/a&b.ics");
        assert!(body.contains("<d:href>/cal/a&amp;b.ics</d:href>"), "{body}");
        let mut reader = Reader::from_str(&body);
        loop {
            match reader.read_event().expect("valid XML") {
                Event::Eof => break,
                _ => continue,
            }
        }
    }

    #[test]
    fn parse_calendar_events_extracts_ok_propstat() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/cal/event1.ics</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"etag-1"</d:getetag>
        <c:calendar-data>BEGIN:VCALENDAR
BEGIN:VEVENT
UID:abc
END:VEVENT
END:VCALENDAR</c:calendar-data>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let events = parse_calendar_events(xml, CAL)
            .expect("valid XML must parse")
            .events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, "/cal/event1.ics");
        assert_eq!(events[0].1, "\"etag-1\"");
        assert!(events[0].2.contains("BEGIN:VEVENT"));
    }

    /// M-1: prop values inside a non-2xx propstat block must be ignored.
    #[test]
    fn parse_calendar_events_ignores_non_2xx_propstat() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/cal/gone.ics</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"junk"</d:getetag>
        <c:calendar-data>SHOULD-BE-IGNORED</c:calendar-data>
      </d:prop>
      <d:status>HTTP/1.1 404 Not Found</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let events = parse_calendar_events(xml, CAL)
            .expect("well-formed XML must parse")
            .events;
        assert!(
            events.is_empty(),
            "data from a 404 propstat must not be committed, got {:?}",
            events
        );
    }

    /// M-1: a response with both a 200 (data) and a 404 (missing prop) block
    /// keeps the 200 data and ignores the 404 block.
    #[test]
    fn parse_calendar_events_mixed_propstats_keeps_ok_data() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/cal/event2.ics</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"etag-2"</d:getetag>
        <c:calendar-data>BEGIN:VCALENDAR
BEGIN:VEVENT
UID:two
END:VEVENT
END:VCALENDAR</c:calendar-data>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
    <d:propstat>
      <d:prop>
        <d:displayname/>
      </d:prop>
      <d:status>HTTP/1.1 404 Not Found</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let events = parse_calendar_events(xml, CAL)
            .expect("well-formed XML must parse")
            .events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, "\"etag-2\"");
        assert!(events[0].2.contains("UID:two"));
    }

    /// M-2: a hard XML parse error is propagated, not silently truncated.
    #[test]
    fn parse_calendar_events_errors_on_malformed_xml() {
        // Mismatched end tag -> quick_xml (check_end_names default) returns Err.
        let xml = "<d:multistatus><d:response></d:nope>";
        let result = parse_calendar_events(xml, CAL);
        assert!(
            result.is_err(),
            "malformed XML must return Err, got {:?}",
            result
        );
    }

    /// CAL-05: iCloud-like Depth-0 multistatus with the `cs:` prefix -> CTag.
    #[test]
    fn cal05_parse_ctag_extracts_value() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<multistatus xmlns="DAV:" xmlns:cs="http://calendarserver.org/ns/">
  <response>
    <href>/123456/calendars/ABC-DEF/</href>
    <propstat>
      <prop>
        <cs:getctag>FT=-@RU=11111111-2222-3333-4444-555555555555@S=42</cs:getctag>
      </prop>
      <status>HTTP/1.1 200 OK</status>
    </propstat>
  </response>
</multistatus>"#;
        assert_eq!(
            parse_ctag(xml).as_deref(),
            Some("FT=-@RU=11111111-2222-3333-4444-555555555555@S=42")
        );
        // Whitespace around the value is trimmed; other prefixes work too.
        let spaced = r#"<d:multistatus xmlns:d="DAV:" xmlns:x="http://calendarserver.org/ns/">
<d:response><d:propstat><d:prop><x:getctag>
   abc-1
</x:getctag></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;
        assert_eq!(parse_ctag(spaced).as_deref(), Some("abc-1"));
    }

    /// CAL-05: absent / empty / non-2xx / broken -> None (never short-circuit).
    #[test]
    fn cal05_parse_ctag_absent_none() {
        let no_prop = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:propstat>
<d:prop><d:displayname>Band</d:displayname></d:prop>
<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_ctag(no_prop), None);

        let empty_selfclosing = r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/">
<d:response><d:propstat><d:prop><cs:getctag/></d:prop>
<d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_ctag(empty_selfclosing), None);

        let empty_text = r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/">
<d:response><d:propstat><d:prop><cs:getctag>   </cs:getctag></d:prop>
<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_ctag(empty_text), None);

        // A value inside a non-2xx propstat must be ignored.
        let non_2xx = r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/">
<d:response><d:propstat><d:prop><cs:getctag>stale</cs:getctag></d:prop>
<d:status>HTTP/1.1 403 Forbidden</d:status></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_ctag(non_2xx), None);

        assert_eq!(parse_ctag(""), None);
        assert_eq!(parse_ctag("<d:multistatus><d:response></d:nope>"), None);
    }

    // -----------------------------------------------------------------------
    // Entity handling (quick-xml >= 0.38: entities arrive as `Event::GeneralRef`)
    // -----------------------------------------------------------------------

    /// Named (`&amp;`, `&lt;`) and numeric (`&#233;`, `&#xE9;`) references in a
    /// calendar displayname and href must come out decoded, spaces intact.
    #[test]
    fn entity_refs_in_calendar_list_are_decoded() {
        let xml = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
<d:response>
  <d:href>/cal/a&amp;b/</d:href>
  <d:propstat><d:prop>
    <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
    <d:displayname>Rock &amp; Roll &lt;Live&gt; Caf&#233; &#xE9;</d:displayname>
  </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
</d:response>
</d:multistatus>"#;
        let cals = parse_calendar_list(xml);
        assert_eq!(cals.len(), 1);
        assert_eq!(cals[0].href, "/cal/a&b/");
        assert_eq!(cals[0].display_name, "Rock & Roll <Live> Caf\u{e9} \u{e9}");
    }

    #[test]
    fn entity_refs_in_principal_and_home_href_are_decoded() {
        let principal = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:propstat><d:prop>
<d:current-user-principal><d:href>/12345/principal/?a=1&amp;b=2&#38;c=3</d:href></d:current-user-principal>
</d:prop></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(
            parse_principal(principal).unwrap(),
            "/12345/principal/?a=1&b=2&c=3"
        );

        let home = r#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:propstat><d:prop>
<c:calendar-home-set><d:href>https://p34-caldav.icloud.com/1/calendars/x&amp;y/</d:href></c:calendar-home-set>
</d:prop></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(
            parse_calendar_home(home).unwrap(),
            "https://p34-caldav.icloud.com/1/calendars/x&y/"
        );
    }

    /// Real iCloud REPORT bodies escape `<`, `&` and CR (`&#13;`) inside
    /// calendar-data. Without GeneralRef handling the text would lose them.
    #[test]
    fn entity_refs_in_report_calendar_data_href_and_etag_are_decoded() {
        let xml = "<d:multistatus xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\">\n\
<d:response>\n\
<d:href>/cal/a&amp;b.ics</d:href>\n\
<d:propstat><d:prop>\n\
<d:getetag>&quot;etag &amp; 1&quot;</d:getetag>\n\
<c:calendar-data>BEGIN:VEVENT&#13;\nSUMMARY:Fish &amp; Chips &lt;3&#13;\nDESCRIPTION:caf&#xE9; &#233;&#13;\nEND:VEVENT</c:calendar-data>\n\
</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>\n\
</d:response></d:multistatus>";
        let events = parse_calendar_events(xml, CAL).unwrap().events;
        assert_eq!(events.len(), 1);
        let (href, etag, data) = &events[0];
        assert_eq!(href, "/cal/a&b.ics");
        assert_eq!(etag, "\"etag & 1\"");
        assert_eq!(
            data,
            "BEGIN:VEVENT\r\nSUMMARY:Fish & Chips <3\r\nDESCRIPTION:caf\u{e9} \u{e9}\r\nEND:VEVENT"
        );
    }

    #[test]
    fn entity_refs_in_ctag_are_decoded() {
        let xml = r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/">
<d:response><d:propstat><d:prop><cs:getctag>FT=a&amp;b@S=&#52;2</cs:getctag></d:prop>
<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_ctag(xml).as_deref(), Some("FT=a&b@S=42"));
    }

    /// Unknown named entities are kept literally (not silently dropped).
    #[test]
    fn unknown_entity_ref_is_kept_literally() {
        let xml = r#"<d:multistatus xmlns:d="DAV:" xmlns:cs="http://calendarserver.org/ns/">
<d:response><d:propstat><d:prop><cs:getctag>a&nbsp;b</cs:getctag></d:prop>
<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
        assert_eq!(parse_ctag(xml).as_deref(), Some("a&nbsp;b"));
    }
}

//! CalDAV XML request templates and response parsers.
//!
//! Uses `quick_xml::Reader` event-based parsing (not serde) for robustness
//! with CalDAV's multiple XML namespaces (DAV:, caldav:, calendarserver:, apple:).

use quick_xml::events::Event;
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
    let mut result: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let local = local_name(&e);
                if local == "current-user-principal" {
                    in_principal = true;
                } else if local == "href" && in_principal {
                    in_href = true;
                }
            }
            Ok(Event::Text(e)) if in_href => {
                if let Ok(text) = e.unescape() {
                    result = Some(text.to_string());
                }
                in_href = false;
            }
            Ok(Event::End(e)) => {
                let local = local_name_end(&e);
                if local == "current-user-principal" {
                    in_principal = false;
                } else if local == "href" {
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
    let mut result: Option<String> = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let local = local_name(&e);
                if local == "calendar-home-set" {
                    in_home_set = true;
                } else if local == "href" && in_home_set {
                    in_href = true;
                }
            }
            Ok(Event::Text(e)) if in_href => {
                if let Ok(text) = e.unescape() {
                    result = Some(text.to_string());
                }
                in_href = false;
            }
            Ok(Event::End(e)) => {
                let local = local_name_end(&e);
                if local == "calendar-home-set" {
                    in_home_set = false;
                } else if local == "href" {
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

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                current_tag = local.clone();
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
                        if attr.key.as_ref() == b"name" && attr.value.as_ref() == b"VEVENT" {
                            supports_vevent = true;
                        }
                    }
                }
            }
            Ok(Event::Text(e)) if in_response => {
                if let Ok(text) = e.unescape() {
                    let text = text.trim().to_string();
                    match current_tag.as_str() {
                        "href" => current_href = text,
                        "displayname" => current_name = text,
                        "calendar-color" => color = Some(text),
                        "getctag" => ctag = Some(text),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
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
            Err(e) => {
                eprintln!("XML parse error in calendar list: {:?}", e);
                break;
            }
            _ => {}
        }
    }

    calendars
}

/// Parse calendar event data from a REPORT multistatus response.
///
/// Returns a list of `(href, etag, calendar_data)` tuples.
/// `calendar_data` contains the full VCALENDAR/VEVENT ICS text.
pub fn parse_calendar_events(xml: &str) -> Vec<(String, String, String)> {
    let mut reader = Reader::from_str(xml);
    let mut events = Vec::new();

    let mut in_response = false;
    let mut current_href = String::new();
    let mut current_etag = String::new();
    let mut current_data = String::new();
    let mut current_tag = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                current_tag = local.clone();
                if local == "response" {
                    in_response = true;
                    current_href.clear();
                    current_etag.clear();
                    current_data.clear();
                }
            }
            Ok(Event::Text(e)) if in_response => {
                if let Ok(text) = e.unescape() {
                    let text_str = text.to_string();
                    match current_tag.as_str() {
                        "href" => current_href.push_str(text_str.trim()),
                        "getetag" => current_etag.push_str(text_str.trim()),
                        "calendar-data" => current_data.push_str(&text_str),
                        _ => {}
                    }
                }
            }
            Ok(Event::CData(e)) if in_response => {
                let text = String::from_utf8_lossy(e.into_inner().as_ref()).to_string();
                match current_tag.as_str() {
                    "href" => current_href.push_str(text.trim()),
                    "getetag" => current_etag.push_str(text.trim()),
                    "calendar-data" => current_data.push_str(&text),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                current_tag.clear();
                let local = local_name_end(&e);
                if local == "response" && in_response {
                    log::debug!(
                        "CalDAV XML Response: href={}, etag_len={}, data_len={}",
                        current_href,
                        current_etag.len(),
                        current_data.len()
                    );
                    if !current_href.is_empty() && !current_data.is_empty() {
                        events.push((
                            current_href.clone(),
                            current_etag.clone(),
                            current_data.clone(),
                        ));
                    } else if !current_href.is_empty() {
                        log::warn!(
                            "CalDAV XML: href={} hat leere calendar-data (uebersprungen)",
                            current_href
                        );
                    }
                    in_response = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                log::error!("XML parse error in calendar events: {:?}", e);
                break;
            }
            _ => {}
        }
    }

    events
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the local name from a start/empty element, stripping any namespace prefix.
fn local_name<'a>(e: &'a quick_xml::events::BytesStart<'a>) -> String {
    String::from_utf8_lossy(e.local_name().as_ref()).to_string()
}

/// Extract the local name from an end element, stripping any namespace prefix.
fn local_name_end<'a>(e: &'a quick_xml::events::BytesEnd<'a>) -> String {
    String::from_utf8_lossy(e.local_name().as_ref()).to_string()
}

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
                log::error!("XML parse error in calendar list: {:?}", e);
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
            Ok(Event::Text(e)) if in_propstat => {
                if let Ok(text) = e.unescape() {
                    match current_tag.as_str() {
                        "getctag" => propstat_ctag.push_str(&text),
                        "status" => propstat_status.push_str(text.trim()),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                current_tag.clear();
                if local_name_end(&e) == "propstat" && in_propstat {
                    in_propstat = false;
                    // "HTTP/1.1 200 OK": the status code is the second token.
                    // A missing status is tolerated, a non-2xx one is not.
                    let status_ok = propstat_status.is_empty()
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

/// Parse calendar event data from a REPORT multistatus response.
///
/// Returns a list of `(href, etag, calendar_data)` tuples.
/// `calendar_data` contains the full VCALENDAR/VEVENT ICS text.
///
/// Per RFC 4918 each `<response>` can carry several `<propstat>` blocks, each
/// with its own `<status>` (e.g. a `200 OK` block holding the data and a
/// separate `404 Not Found` block for props the server lacks). `getetag` and
/// `calendar-data` are therefore only honoured from a 2xx propstat — values in
/// a non-2xx block are ignored (M-1). A hard XML parse error is propagated as
/// `Err` so the caller can surface "CalDAV-XML kaputt" instead of silently
/// seeing an empty calendar (M-2).
pub fn parse_calendar_events(xml: &str) -> Result<Vec<(String, String, String)>, String> {
    let mut reader = Reader::from_str(xml);
    let mut events = Vec::new();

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
    let mut current_tag = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let local = local_name(&e);
                current_tag = local.clone();
                match local.as_str() {
                    "response" => {
                        in_response = true;
                        current_href.clear();
                        current_etag.clear();
                        current_data.clear();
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
            Ok(Event::Text(e)) if in_response => {
                if let Ok(text) = e.unescape() {
                    let text_str = text.to_string();
                    match current_tag.as_str() {
                        "href" => current_href.push_str(text_str.trim()),
                        "getetag" if in_propstat => propstat_etag.push_str(text_str.trim()),
                        "calendar-data" if in_propstat => propstat_data.push_str(&text_str),
                        "status" if in_propstat => propstat_status.push_str(text_str.trim()),
                        _ => {}
                    }
                }
            }
            Ok(Event::CData(e)) if in_response => {
                let text = String::from_utf8_lossy(e.into_inner().as_ref()).to_string();
                match current_tag.as_str() {
                    "href" => current_href.push_str(text.trim()),
                    "getetag" if in_propstat => propstat_etag.push_str(text.trim()),
                    "calendar-data" if in_propstat => propstat_data.push_str(&text),
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                current_tag.clear();
                let local = local_name_end(&e);
                match local.as_str() {
                    "propstat" if in_propstat => {
                        // Commit prop values only from a successful propstat. An
                        // empty status is treated as OK to stay robust against
                        // servers that omit it (standard responses always set it).
                        let ok = propstat_status.is_empty() || propstat_status.contains("200");
                        if ok {
                            current_etag.push_str(&propstat_etag);
                            current_data.push_str(&propstat_data);
                        }
                        in_propstat = false;
                    }
                    "response" if in_response => {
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
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                log::error!("XML parse error in calendar events: {:?}", e);
                return Err(format!("CalDAV-XML konnte nicht geparst werden: {}", e));
            }
            _ => {}
        }
    }

    Ok(events)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        let events = parse_calendar_events(xml).expect("valid XML must parse");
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
        let events = parse_calendar_events(xml).expect("well-formed XML must parse");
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
        let events = parse_calendar_events(xml).expect("well-formed XML must parse");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].1, "\"etag-2\"");
        assert!(events[0].2.contains("UID:two"));
    }

    /// M-2: a hard XML parse error is propagated, not silently truncated.
    #[test]
    fn parse_calendar_events_errors_on_malformed_xml() {
        // Mismatched end tag -> quick_xml (check_end_names default) returns Err.
        let xml = "<d:multistatus><d:response></d:nope>";
        let result = parse_calendar_events(xml);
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
}

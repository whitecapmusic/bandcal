//! Shared feed-URL utilities (FEED-08).
//!
//! Vorher gab es ZWEI divergente Normalisierungs-Implementierungen: eine
//! private `fn normalize_feed_url` in `commands/blockers.rs` (case-sensitiv,
//! kein `webcals://`-Sonderfall dokumentiert) und eine eigene Inline-Logik in
//! `commands/feeds.rs::validate_feed` (nur lowercase `webcal://`, kein
//! `webcals://` ueberhaupt). AUD-059: `Webcal://...`/`WEBCALS://...` liefen an
//! beiden Stellen unnormalisiert durch. Dieses Modul ist die EINE Quelle der
//! Wahrheit fuer beide Call-Sites.
//!
//! `normalize_feed_url` ist zugleich die verbindliche Referenz-Semantik fuer
//! die SQL-Normalisierung der Migration `20260722000017` (Task 2, Schritt
//! a.2): SQLite `substr` ist char-basiert, diese Rust-Form ist byte-basiert --
//! fuer die Match-Entscheidung sind beide aequivalent, weil ein Nicht-ASCII-
//! Byte im Praefixfenster BEIDE Vergleiche scheitern laesst und ein
//! ASCII-Praefix char==byte-deckungsgleich ist.

use std::fmt;
use std::net::IpAddr;

/// Normalize a feed URL's scheme: `webcal://`/`webcals://` (case-insensitive,
/// e.g. `Webcal://`, `WEBCALS://`) become `https://`; every other URL is
/// returned unchanged. The rest of the URL (host + path) is preserved
/// byte-identical -- paths are case-sensitive.
///
/// Implementierungsform ist VERBINDLICH (Runde-4-Nebenbefund): eine naive
/// Char-Slice-Form wie `&url[..9]` PANICT bei einem Multibyte-Zeichen an
/// Byteposition <9 (z.B. `"webcal:/é..."`). Die untenstehende
/// Byte-Laenge-plus-`eq_ignore_ascii_case`-Form ist dagegen beweisbar
/// panic-frei: `eq_ignore_ascii_case` gegen einen reinen ASCII-Vergleichswert
/// kann nur matchen, wenn die verglichenen Bytes selbst ASCII sind -- ein
/// ASCII-Praefix ist immer eine gueltige char-Grenze, das nachfolgende
/// `&url[9..]`/`&url[10..]`-Slicing kann also nie mitten in einem Zeichen
/// landen. webcals wird zuerst geprueft (reine Lesbarkeit -- ein
/// `webcal://`-Match bei Byte-Laenge 9 kann auf einen `webcals://`-String
/// ohnehin nicht anspringen, da Byte 7 dort `s` statt `:` ist; beide
/// Pruefungen sind disjunkt, die Reihenfolge ist damit unkritisch).
pub fn normalize_feed_url(url: &str) -> String {
    let bytes = url.as_bytes();
    if bytes.len() >= 10 && bytes[..10].eq_ignore_ascii_case(b"webcals://") {
        format!("https://{}", &url[10..])
    } else if bytes.len() >= 9 && bytes[..9].eq_ignore_ascii_case(b"webcal://") {
        format!("https://{}", &url[9..])
    } else {
        url.to_string()
    }
}

/// Host einer geparsten Adresse: ein Name oder ein IP-Literal.
///
/// Eigener Typ, weil `url::Host` von reqwest nicht weitergegeben wird und `url`
/// keine direkte Abhängigkeit werden soll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UrlHost {
    Name(String),
    Ip(IpAddr),
}

/// Schreibweise ohne eckige Klammern, auch bei IPv6.
impl fmt::Display for UrlHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UrlHost::Name(name) => f.write_str(name),
            UrlHost::Ip(ip) => ip.fmt(f),
        }
    }
}

/// Der Host, den reqwest für `url` anspricht (SEC-01). Prüfung, Pin und Anfrage
/// lesen ihn aus dem Parser, nie aus dem Text.
pub(crate) fn url_host(url: &reqwest::Url) -> Option<UrlHost> {
    if let Some(domain) = url.domain() {
        return Some(UrlHost::Name(domain.to_string()));
    }
    // `host_str` liefert IPv6 mit Klammern.
    let host = url.host_str()?;
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse().ok().map(UrlHost::Ip)
}

/// Gleiches Schema, gleicher Host, gleicher Port (Standardport eingerechnet).
/// Ohne Host nie gleich.
pub(crate) fn same_origin(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    let host = url_host(a);
    a.scheme() == b.scheme()
        && host.is_some()
        && host == url_host(b)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Returns the host, if `url` is syntactically an absolute `https://` URL
/// with a non-empty host; otherwise `None`.
///
/// Nur ein lokaler Syntax-Check (Schema und Host), KEIN SSRF-/DNS-Guard -- der
/// laeuft ueber `net_safety::fetch_feed_pinned` (Pruefung und Pin je Hop) zur
/// Sync-/Validate-Zeit.
pub fn https_host(url: &str) -> Option<String> {
    const PREFIX: &[u8] = b"https://";
    let bytes = url.as_bytes();
    if bytes.len() <= PREFIX.len() || !bytes[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    // Der Parser ueberspringt zusaetzliche Schraegstriche: Aus `https:///pfad`
    // wuerde sonst der Host `pfad`.
    if matches!(bytes[PREFIX.len()], b'/' | b'\\' | b'?' | b'#') {
        return None;
    }
    let parsed = reqwest::Url::parse(url).ok()?;
    url_host(&parsed).map(|host| host.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- normalize_feed_url: relocated regression net (blockers.rs) --------

    #[test]
    fn test_normalize_webcal() {
        assert_eq!(
            normalize_feed_url("webcal://example.com/cal.ics"),
            "https://example.com/cal.ics"
        );
    }

    #[test]
    fn test_normalize_webcals() {
        assert_eq!(
            normalize_feed_url("webcals://example.com/cal.ics"),
            "https://example.com/cal.ics"
        );
    }

    #[test]
    fn test_normalize_https_unchanged() {
        assert_eq!(
            normalize_feed_url("https://example.com/cal.ics"),
            "https://example.com/cal.ics"
        );
    }

    #[test]
    fn test_normalize_http_unchanged() {
        assert_eq!(
            normalize_feed_url("http://example.com/cal.ics"),
            "http://example.com/cal.ics"
        );
    }

    // -- normalize_feed_url: case-insensitivity (FEED-08 / AUD-059) --------

    #[test]
    fn normalize_webcal_case_insensitive() {
        assert_eq!(
            normalize_feed_url("Webcal://example.com/x"),
            "https://example.com/x"
        );
    }

    #[test]
    fn normalize_webcals_case_insensitive() {
        assert_eq!(
            normalize_feed_url("WEBCALS://example.com/x"),
            "https://example.com/x"
        );
    }

    #[test]
    fn normalize_preserves_path_case() {
        assert_eq!(
            normalize_feed_url("webcal://Example.com/CamelCase.ics"),
            "https://Example.com/CamelCase.ics"
        );
    }

    // -- normalize_feed_url: multibyte panic regression ---------------------

    #[test]
    fn normalize_multibyte_prefix_does_not_panic() {
        assert_eq!(normalize_feed_url("webcal:/é"), "webcal:/é");
    }

    #[test]
    fn normalize_multibyte_inside_prefix_does_not_panic() {
        assert_eq!(normalize_feed_url("wébcal://x"), "wébcal://x");
    }

    // -- https_host -----------------------------------------------------------

    #[test]
    fn https_host_returns_host_for_valid_url() {
        assert_eq!(
            https_host("https://example.com/feed.ics"),
            Some("example.com".to_string())
        );
    }

    #[test]
    fn https_host_rejects_http_scheme() {
        assert_eq!(https_host("http://example.com/"), None);
    }

    #[test]
    fn https_host_rejects_empty_host() {
        assert_eq!(https_host("https:///pfad"), None);
    }

    #[test]
    fn https_host_rejects_missing_scheme() {
        assert_eq!(https_host("kein-schema"), None);
    }

    #[test]
    fn https_host_rejects_empty_string() {
        assert_eq!(https_host(""), None);
    }

    // -- SEC-01: Host aus dem Parser ----------------------------------------

    #[test]
    fn sec01_https_host_is_the_requested_host() {
        for url in [
            "https://127.0.0.1#@8.8.8.8/x",
            "https://127.0.0.1?@8.8.8.8/x",
            "https://127.0.0.1\\@8.8.8.8/x",
        ] {
            assert_eq!(https_host(url), Some("127.0.0.1".to_string()), "{url}");
        }
        assert_eq!(https_host("https://[::1]:8443/x"), Some("::1".to_string()));
        assert_eq!(
            https_host("https://user:pw@Host.Example/x"),
            Some("host.example".to_string())
        );
    }

    #[test]
    fn sec01_url_host_tells_names_from_ip_literals() {
        let host = |url| url_host(&reqwest::Url::parse(url).unwrap());
        assert_eq!(
            host("https://example.com/"),
            Some(UrlHost::Name("example.com".to_string()))
        );
        assert_eq!(
            host("https://[2001:db8::1]/"),
            Some(UrlHost::Ip("2001:db8::1".parse().unwrap()))
        );
        assert_eq!(
            host("https://0x7f.1/"),
            Some(UrlHost::Ip("127.0.0.1".parse().unwrap()))
        );
        assert_eq!(host("mailto:a@example.com"), None);
    }

    #[test]
    fn sec01_same_origin_compares_scheme_host_and_port() {
        let same = |a, b| {
            same_origin(
                &reqwest::Url::parse(a).unwrap(),
                &reqwest::Url::parse(b).unwrap(),
            )
        };
        assert!(same("https://a.example/x", "https://A.EXAMPLE:443/y"));
        assert!(!same("https://a.example/", "http://a.example/"));
        assert!(!same("https://a.example/", "https://b.example/"));
        assert!(!same("https://a.example/", "https://a.example:8443/"));
        assert!(!same("mailto:a@example.com", "mailto:a@example.com"));
    }
}

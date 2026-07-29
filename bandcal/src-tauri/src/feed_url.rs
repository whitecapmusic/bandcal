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

/// Returns the host, if `url` is syntactically an absolute `https://` URL
/// with a non-empty host; otherwise `None`.
///
/// Bewusstes lokales Duplikat von `net_safety::scheme_and_host` (dort
/// modul-privat, `pub(crate)`) -- dieser Plan darf `net_safety.rs` nicht
/// anfassen (Wave-1 File-Ownership: die Datei gehoert exklusiv Plan 03-03,
/// Gegencheck B9). Nur ein lokaler Syntax-Check (Schema + nicht-leerer Host),
/// KEIN SSRF-/DNS-Guard -- der laeuft weiterhin ausschliesslich ueber
/// `net_safety::fetch_feed_pinned` (Per-Hop-Validierung+Pinning) zur
/// Sync-/Validate-Zeit.
pub fn https_host(url: &str) -> Option<String> {
    const PREFIX: &[u8] = b"https://";
    if url.len() < PREFIX.len()
        || !url.as_bytes()[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
    {
        return None;
    }
    let rest = &url[PREFIX.len()..];
    // Authority endet am ersten '/' (Pfad-Beginn) oder am String-Ende.
    let authority = rest.split('/').next().unwrap_or(rest);
    if authority.is_empty() {
        return None;
    }
    // Optionales "user:pass@" abstreifen.
    let after_userinfo = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(v6_rest) = after_userinfo.strip_prefix('[') {
        // IPv6-Literal: "[::1]:443" -> "::1"
        v6_rest.split(']').next().unwrap_or(v6_rest).to_string()
    } else {
        after_userinfo
            .split(':')
            .next()
            .unwrap_or(after_userinfo)
            .to_string()
    };
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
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
}

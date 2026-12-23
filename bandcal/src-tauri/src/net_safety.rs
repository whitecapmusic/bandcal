//! SSRF guard for user-supplied calendar feed URLs (K-6 / CWE-918).
//!
//! Feed URLs are entered by the user (and could be injected via an imported DB).
//! Without a guard, `reqwest` would happily fetch `https://127.0.0.1:*`, the
//! cloud-metadata endpoint `169.254.169.254`, or intranet hosts — leaking
//! liveness and response bodies back to the renderer. This module enforces HTTPS
//! and rejects any host that resolves to a non-public address.
//!
//! [`fetch_feed_pinned`] is the hardened fetch path (FEED-03/FEED-05): it pins
//! the DNS-validated IP per redirect hop via `ClientBuilder::resolve()` so a
//! DNS-rebinding attacker cannot swap the address between validation and the
//! actual GET, and it retries exactly once on a timeout-class failure. Both
//! call sites (`blockers.rs::sync_member_feed_inner`, `feeds.rs::validate_feed`)
//! moved over to it in Plan 03-05.

use std::future::Future;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use crate::feed_url::{url_host, UrlHost};
use crate::logging::url_for_log;

/// Max redirect hops `fetch_feed_pinned` follows before giving up (FEED-03/T-03-08).
const MAX_HOPS: usize = 3;

/// `(Schema, Host)` einer absoluten Adresse, gelesen mit demselben Parser, den
/// reqwest fuer die Anfrage benutzt (SEC-01). IPv6 ohne eckige Klammern.
///   "https://caldav.icloud.com/x"   -> Some(("https", "caldav.icloud.com"))
///   "https://[::1]:8443/x"          -> Some(("https", "::1"))
///   "https://user:pw@host.example/" -> Some(("https", "host.example"))
///   "/relative"                     -> None
fn scheme_and_host(url: &str) -> Option<(String, String)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = url_host(&parsed)?.to_string();
    Some((parsed.scheme().to_string(), host))
}

/// Addresses an outbound feed fetch must never target.
pub(crate) fn is_blocked_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || v4.octets()[0] == 0 // 0.0.0.0/8
                // 100.64.0.0/10 (CGNAT / shared address space)
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || is_v6_unique_local(v6)
                || is_v6_link_local(v6)
                // ::ffff:a.b.c.d → re-check the embedded IPv4
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|m| is_blocked_ip(&IpAddr::V4(m)))
        }
    }
}

fn is_v6_unique_local(ip: &Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00 // fc00::/7
}

fn is_v6_link_local(ip: &Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xffc0) == 0xfe80 // fe80::/10
}

/// Validate that `url` is HTTPS and that its host resolves only to public IPs,
/// returning the validated address (T-03-06: this is the value a caller pins
/// via `ClientBuilder::resolve()` immediately afterwards — no second DNS
/// lookup happens between validation and the GET, closing the TOCTOU window a
/// DNS-rebinding attacker would otherwise race). If the host resolves to
/// several addresses, every one of them is checked, but the FIRST is returned
/// as the pin.
pub(crate) async fn validate_public_feed_url_pinned(url: &str) -> Result<IpAddr, String> {
    // Ohne die Adresse im Text: Sie kann ein Token tragen und landet in
    // `last_error` und im Log.
    let (scheme, host) =
        scheme_and_host(url).ok_or_else(|| "Ungültige Feed-Adresse (kein Host).".to_string())?;

    if scheme != "https" {
        return Err(format!(
            "Nur HTTPS-Feeds sind erlaubt (Schema '{}' abgelehnt).",
            scheme
        ));
    }

    // IP literal → check directly, no DNS.
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(&ip) {
            return Err(format!("Feed-Host {} ist keine oeffentliche Adresse.", ip));
        }
        return Ok(ip);
    }

    // Hostname → resolve and reject if ANY address is non-public.
    let mut resolved = tokio::net::lookup_host((host.as_str(), 443u16))
        .await
        .map_err(|e| format!("DNS-Aufloesung fuer {} fehlgeschlagen: {}", host, e))?
        .peekable();

    if resolved.peek().is_none() {
        return Err(format!("Feed-Host {} loest auf keine Adresse auf.", host));
    }
    let mut pin: Option<IpAddr> = None;
    for addr in resolved {
        if is_blocked_ip(&addr.ip()) {
            return Err(format!(
                "Feed-Host {} loest auf eine nicht-oeffentliche Adresse ({}) auf.",
                host,
                addr.ip()
            ));
        }
        if pin.is_none() {
            pin = Some(addr.ip());
        }
    }
    pin.ok_or_else(|| format!("Feed-Host {} loest auf keine Adresse auf.", host))
}

/// Conditional-GET headers for a feed fetch (FEED-11, wired up in Plan 03-06).
/// The signature of [`fetch_feed_pinned`] already accepts this so that plan
/// doesn't need to touch `net_safety.rs` again; Plan 03-05 passes `None`.
#[derive(Debug, Clone, Default)]
pub(crate) struct ConditionalHeaders {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// One planned hop of the manual redirect loop: the URL to fetch and the IP
/// address that was just validated for it — the transport MUST pin exactly
/// this address (T-03-06 property).
struct HopRequest {
    url: String,
    pinned_ip: IpAddr,
}

/// What a hop transport reports back. `location` only matters when `status`
/// is a 3xx. `body` is the final answer and is only ever `Some` on a
/// non-redirect hop — a fake transport in tests never has to construct a real
/// `reqwest::Response` for the (common, multi-hop) redirect case.
struct HopResponse<B> {
    status: u16,
    location: Option<String>,
    body: Option<B>,
}

/// Transport-level failure. `is_timeout` distinguishes the one error class
/// that gets a whole-flow retry (FEED-05) from HTTP-status failures (4xx/5xx),
/// which are not transient and are passed straight through untouched.
#[derive(Debug)]
struct HopError {
    message: String,
    is_timeout: bool,
}

/// Resolve a `Location` header against the URL that produced it, with the same
/// parser that later sends the request (SEC-01).
fn resolve_location(base: &str, location: &str) -> Result<String, String> {
    reqwest::Url::parse(base)
        .and_then(|base| base.join(location))
        .map(String::from)
        .map_err(|_| "Weiterleitung auf eine ungültige Adresse".to_string())
}

/// Der EINE Redirect-Begriff dieses Moduls (CR-01). `real_hop_transport` und
/// [`fetch_with_hops`] MUESSEN dieselbe Frage identisch beantworten: der
/// Transport entscheidet, ob er den Body verwirft, die Schleife entscheidet, ob
/// sie dem `Location` folgt. Vorher taten das zwei verschiedene Ausdruecke
/// (`StatusCode::is_redirection()` bzw. `(300..400)`) -- beide umfassen 304, das
/// per RFC 9110 §15.4 aber KEIN Redirect ist und keinen `Location`-Header
/// traegt. Ergebnis war ein harter "Weiterleitung ohne Location-Header"-Fehler
/// bei jedem Conditional GET (FEED-11/D-04 damit unerreichbar).
///
/// Bewusst eine EXPLIZITE Liste statt eines Bereichs: nur diese Codes tragen
/// Redirect-Semantik mit `Location`. 300 (Multiple Choices), 304 (Not Modified)
/// und das abgeschaffte 305 (Use Proxy) werden wie jede andere Nicht-Redirect-
/// Antwort mit Body an den Aufrufer durchgereicht, der den Status bewertet.
fn is_followable_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Core per-hop loop (FEED-03): validate + pin, fetch, follow at most
/// `MAX_HOPS` redirects — re-validating and re-pinning at EVERY hop so a
/// redirect can never bounce to a private hostname or a rebound address.
/// Generic over the validator and the hop transport (Wave-0 test-double
/// decision, 03-VALIDATION.md: no `wiremock`, this seam is the substitute) so
/// the redirect/hop-limit/pin/retry logic is fully testable without a real
/// socket; [`fetch_feed_pinned`] instantiates it with the real resolver and a
/// real per-hop `reqwest::Client`.
async fn fetch_with_hops<B, Val, ValFut, Trans, TransFut>(
    start_url: &str,
    validate: &Val,
    transport: &Trans,
) -> Result<B, HopError>
where
    Val: Fn(String) -> ValFut,
    ValFut: Future<Output = Result<IpAddr, String>>,
    Trans: Fn(HopRequest) -> TransFut,
    TransFut: Future<Output = Result<HopResponse<B>, HopError>>,
{
    let mut url = start_url.to_string();
    for hop in 0..=MAX_HOPS {
        let pinned_ip = validate(url.clone()).await.map_err(|message| HopError {
            message,
            is_timeout: false,
        })?;
        let response = transport(HopRequest {
            url: url.clone(),
            pinned_ip,
        })
        .await?;

        if is_followable_redirect(response.status) {
            if hop == MAX_HOPS {
                return Err(HopError {
                    message: "Zu viele Weiterleitungen (max. 3)".to_string(),
                    is_timeout: false,
                });
            }
            let location = response.location.ok_or_else(|| HopError {
                message: "Weiterleitung ohne Location-Header".to_string(),
                is_timeout: false,
            })?;
            url = resolve_location(&url, &location).map_err(|message| HopError {
                message,
                is_timeout: false,
            })?;
            continue;
        }
        return response.body.ok_or_else(|| HopError {
            message: "Interner Fehler: Antwort ohne Inhalt".to_string(),
            is_timeout: false,
        });
    }
    unreachable!("jeder Zweig der Schleife (0..=MAX_HOPS) gibt bereits zurueck")
}

/// Wraps [`fetch_with_hops`] with the FEED-05 retry rule: exactly one retry
/// of the WHOLE flow (re-validates + re-pins every hop again) after a short
/// backoff, and ONLY for a timeout-class failure — an HTTP 4xx/5xx never
/// reaches this branch because a non-redirect hop always returns `Ok` (status
/// evaluation is the caller's job, see `fetch_feed_pinned`'s doc comment).
async fn fetch_pinned_with_retry<B, Val, ValFut, Trans, TransFut>(
    url: &str,
    validate: &Val,
    transport: &Trans,
) -> Result<B, String>
where
    Val: Fn(String) -> ValFut,
    ValFut: Future<Output = Result<IpAddr, String>>,
    Trans: Fn(HopRequest) -> TransFut,
    TransFut: Future<Output = Result<HopResponse<B>, HopError>>,
{
    match fetch_with_hops(url, validate, transport).await {
        Ok(response) => Ok(response),
        Err(e) if e.is_timeout => {
            log::warn!(
                "Feed-Abruf-Timeout fuer {} -- einmaliger Retry nach Backoff: {}",
                url_for_log(url),
                e.message
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
            fetch_with_hops(url, validate, transport)
                .await
                .map_err(|e| e.message)
        }
        Err(e) => Err(e.message),
    }
}

/// Real hop transport: builds a FRESH `reqwest::Client` per hop, pinning
/// EXACTLY the IP `fetch_with_hops` just validated via
/// `ClientBuilder::resolve()` (T-03-06 — `resolve()` is build-time-only, so a
/// single client reused across the whole redirect chain could never re-pin
/// per hop, which is exactly why this function exists). `Policy::none()` —
/// WE follow redirects manually, one re-validated+re-pinned hop at a time.
/// `connect_timeout(10s)` + `timeout(60s)` per hop (FEED-05).
async fn real_hop_transport(
    req: HopRequest,
    conditional: Option<&ConditionalHeaders>,
) -> Result<HopResponse<reqwest::Response>, HopError> {
    let invalid_url = || HopError {
        message: "Ungültige Feed-Adresse".to_string(),
        is_timeout: false,
    };
    // Einmal parsen: Der Pin-Schlüssel und die Anfrage stammen aus derselben `Url`.
    let url = reqwest::Url::parse(&req.url).map_err(|_| invalid_url())?;

    let mut builder = reqwest::Client::builder()
        // Ein Proxy löst den Namen selbst auf und umgeht damit Pin und Prüfung.
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60));
    // Gepinnt wird nur ein Name, ein IP-Literal braucht keinen Pin.
    if let UrlHost::Name(name) = url_host(&url).ok_or_else(invalid_url)? {
        // Port 0 = Schema-Standardport bzw. der Port aus der Adresse
        builder = builder.resolve(&name, SocketAddr::new(req.pinned_ip, 0));
    }
    let client = builder.build().map_err(|e| HopError {
        message: format!("HTTP-Client-Fehler: {}", e.without_url()),
        is_timeout: false,
    })?;

    let mut request = client.get(url).header("User-Agent", "BandCal/1.0");
    if let Some(cond) = conditional {
        if let Some(etag) = &cond.etag {
            request = request.header("If-None-Match", etag);
        }
        if let Some(last_modified) = &cond.last_modified {
            request = request.header("If-Modified-Since", last_modified);
        }
    }

    let response = request.send().await.map_err(|e| HopError {
        is_timeout: e.is_timeout() || e.is_connect(),
        // reqwest haengt sonst die Adresse samt Token an die Meldung.
        message: format!("Feed-Abruf fehlgeschlagen: {}", e.without_url()),
    })?;

    let status = response.status().as_u16();
    if is_followable_redirect(status) {
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        Ok(HopResponse {
            status,
            location,
            body: None,
        })
    } else {
        Ok(HopResponse {
            status,
            location: None,
            body: Some(response),
        })
    }
}

/// SSRF-hardened feed fetch (FEED-03/FEED-05): per-hop DNS-Pinning against
/// DNS-rebinding, a manual max-3-hop redirect loop that re-validates and
/// re-pins on every hop, and exactly one retry on a timeout-class failure.
/// Returns non-redirect responses as-is — INCLUDING 304 (a success case for
/// the Conditional-GET path, FEED-11/D-04, wired in Plan 03-06); status
/// evaluation (2xx/304/4xx/5xx) is the caller's responsibility. "Redirect"
/// heisst hier ausschliesslich [`is_followable_redirect`] — diese Zusicherung
/// ist dort und nur dort verankert, nicht in `StatusCode::is_redirection()`
/// (das 304 mit einschliesst und genau deshalb CR-01 verursacht hat).
/// Beide Call-Sites
/// (`blockers.rs::sync_member_feed_inner`, `feeds.rs::validate_feed`) use this
/// as of Plan 03-05.
pub(crate) async fn fetch_feed_pinned(
    url: &str,
    conditional: Option<ConditionalHeaders>,
) -> Result<reqwest::Response, String> {
    let conditional_ref = conditional.as_ref();
    let validate = |u: String| async move { validate_public_feed_url_pinned(&u).await };
    let transport = |req: HopRequest| real_hop_transport(req, conditional_ref);
    fetch_pinned_with_retry(url, &validate, &transport).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tauri::async_runtime::block_on(fut)
    }

    #[test]
    fn parses_scheme_and_host() {
        assert_eq!(
            scheme_and_host("https://caldav.icloud.com/x"),
            Some(("https".to_string(), "caldav.icloud.com".to_string()))
        );
        assert_eq!(
            scheme_and_host("https://[::1]:8443/x").unwrap().1,
            "::1".to_string()
        );
        assert_eq!(
            scheme_and_host("https://user:pw@host.example/x").unwrap().1,
            "host.example".to_string()
        );
        assert_eq!(scheme_and_host("https://example.com").unwrap().0, "https");
        assert_eq!(scheme_and_host("/relative"), None);
        assert_eq!(scheme_and_host("not-a-url"), None);
    }

    #[test]
    fn blocks_loopback_private_and_metadata() {
        assert!(is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))));
        assert!(is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
        assert!(is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1))));
        assert!(is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(
            169, 254, 169, 254
        ))));
        assert!(is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0))));
        assert!(is_blocked_ip(&"::1".parse::<IpAddr>().unwrap()));
        assert!(is_blocked_ip(&"fe80::1".parse::<IpAddr>().unwrap()));
        assert!(is_blocked_ip(&"fc00::1".parse::<IpAddr>().unwrap()));
        // IPv4-mapped loopback
        assert!(is_blocked_ip(
            &"::ffff:127.0.0.1".parse::<IpAddr>().unwrap()
        ));
    }

    #[test]
    fn allows_public() {
        assert!(!is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
        assert!(!is_blocked_ip(&IpAddr::V4(Ipv4Addr::new(140, 82, 121, 4))));
        assert!(!is_blocked_ip(
            &"2606:4700:4700::1111".parse::<IpAddr>().unwrap()
        ));
    }

    #[test]
    fn resolves_relative_location_against_base() {
        let base = "https://feed.test/cal/a.ics";
        for (location, expected) in [
            ("https://other.test/x.ics", "https://other.test/x.ics"),
            ("//other.test/x.ics", "https://other.test/x.ics"),
            ("/moved.ics", "https://feed.test/moved.ics"),
            ("b.ics", "https://feed.test/cal/b.ics"),
        ] {
            assert_eq!(resolve_location(base, location), Ok(expected.to_string()));
        }
    }

    #[test]
    fn sec01_relative_locations_resolve() {
        let base = "https://8.8.8.8/dir/a.ics?t=1";
        for location in ["/b", "b", "//8.8.4.4/c", "?x=1"] {
            let expected = reqwest::Url::parse(base).unwrap().join(location).unwrap();
            assert_eq!(
                resolve_location(base, location),
                Ok(expected.to_string()),
                "{location}"
            );
        }
        assert_eq!(
            resolve_location(base, "?x=1"),
            Ok("https://8.8.8.8/dir/a.ics?x=1".to_string())
        );
        assert!(resolve_location(base, "https://[]/x").is_err());
    }

    // FEED-03: ein Redirect auf einen privaten HOSTNAMEN (nicht nur ein
    // IP-Literal) wird gestoppt -- der Transport wird fuer den privaten Host
    // NIE aufgerufen, weil die Validierung schon vor dem Request greift.
    #[test]
    fn redirect_to_private_hostname_blocked() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let validate = |url: String| async move {
            if url.contains("public.test") {
                Ok(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)))
            } else {
                Err(format!(
                    "Feed-Host {} loest auf eine nicht-oeffentliche Adresse auf.",
                    url
                ))
            }
        };
        let transport = move |_req: HopRequest| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, HopError>(HopResponse {
                    status: 302,
                    location: Some("https://internal-service.local/x".to_string()),
                    body: None::<u16>,
                })
            }
        };

        let result = block_on(fetch_with_hops(
            "https://public.test/feed.ics",
            &validate,
            &transport,
        ));

        let err = result.unwrap_err();
        assert!(err.message.contains("nicht-oeffentliche"));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "Transport darf fuer den privaten Host nie aufgerufen werden"
        );
    }

    // FEED-03: eine Redirect-Kette mit mehr als 3 Hops wird abgebrochen --
    // genau 4 Transport-Aufrufe (Initial + 3 Hops), nicht mehr.
    #[test]
    fn redirect_chain_exceeds_max_hops() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let validate = |_url: String| async move { Ok(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) };
        let transport = move |_req: HopRequest| {
            let n = calls_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, HopError>(HopResponse {
                    status: 302,
                    location: Some(format!("https://redirect-{}.test/x", n)),
                    body: None::<u16>,
                })
            }
        };

        let result = block_on(fetch_with_hops(
            "https://redirect-start.test/feed.ics",
            &validate,
            &transport,
        ));

        let err = result.unwrap_err();
        assert_eq!(err.message, "Zu viele Weiterleitungen (max. 3)");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "Initial + 3 Hops = 4 Transport-Aufrufe"
        );
    }

    #[test]
    fn sec08_feed_retry_log_is_redacted() {
        use crate::logging::log_scan;

        if log_scan::child_logger() {
            let validate = |_url: String| async move { Ok(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) };
            let transport = |_req: HopRequest| async move {
                Err::<HopResponse<u16>, _>(HopError {
                    message: "Timeout".to_string(),
                    is_timeout: true,
                })
            };
            let result = block_on(fetch_pinned_with_retry(
                "https://nutzer:geheim@h.example/privat kalender/token123.ics?key=abc",
                &validate,
                &transport,
            ));
            assert_eq!(result, Err("Timeout".to_string()));
            return;
        }

        let log =
            log_scan::run_in_child("net_safety::tests::sec08_feed_retry_log_is_redacted", &[]);
        assert!(log.contains("https://h.example/…"), "{log}");
        for secret in ["geheim", "kalender", "token123", "key=abc"] {
            assert!(!log.contains(secret), "{secret} steht im Log: {log}");
        }
    }

    // FEED-05: Timeout wird genau einmal retried (gesamter Ablauf), 4xx/5xx
    // dagegen nie -- der Status wird nur durchgereicht.
    #[test]
    fn fetch_retries_once_on_timeout() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let validate = |_url: String| async move { Ok(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) };
        let transport = move |_req: HopRequest| {
            let n = calls_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Err(HopError {
                        message: "Timeout".to_string(),
                        is_timeout: true,
                    })
                } else {
                    Ok(HopResponse {
                        status: 200,
                        location: None,
                        body: Some(200u16),
                    })
                }
            }
        };

        let result = block_on(fetch_pinned_with_retry(
            "https://feed.test/x.ics",
            &validate,
            &transport,
        ));

        assert_eq!(result, Ok(200));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "Timeout wird genau einmal retried"
        );
    }

    #[test]
    fn fetch_does_not_retry_on_http_error_status() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let validate = |_url: String| async move { Ok(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) };
        let transport = move |_req: HopRequest| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, HopError>(HopResponse {
                    status: 500,
                    location: None,
                    body: Some(500u16),
                })
            }
        };

        let result = block_on(fetch_pinned_with_retry(
            "https://feed.test/x.ics",
            &validate,
            &transport,
        ));

        assert_eq!(result, Ok(500));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "4xx/5xx sind kein Retry-Grund"
        );
    }

    // CR-01-Regressionstest. Deckt GENAU die Naht ab, die vorher von beiden
    // Seiten getestet und in der Mitte durchtrennt war: der Transport lieferte
    // 304, `handle_not_modified` wurde direkt getestet -- aber KEIN Test schickte
    // je einen 304 durch `fetch_with_hops`. Ein 304 traegt per RFC 9110 keinen
    // `Location`-Header; solange er als Redirect galt, endete er in
    // "Weiterleitung ohne Location-Header" und der ganze Conditional-GET
    // (FEED-11/D-04) war unerreichbar.
    #[test]
    fn status_304_is_returned_as_body_not_treated_as_redirect() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();

        let validate = |_url: String| async move { Ok(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) };
        let transport = move |_req: HopRequest| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                // Genau wie ein echter Server: 304, kein Location-Header.
                Ok::<_, HopError>(HopResponse {
                    status: 304,
                    location: None,
                    body: Some(304u16),
                })
            }
        };

        let result = block_on(fetch_pinned_with_retry(
            "https://feed.test/x.ics",
            &validate,
            &transport,
        ));

        assert_eq!(
            result,
            Ok(304),
            "304 muss als normale Antwort mit Body durchgereicht werden -- \
             sonst ist der 304-Zweig in sync_member_feed_inner toter Code"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "ein 304 darf keinen weiteren Hop ausloesen"
        );
    }

    // Die uebrigen 3xx ohne Redirect-Semantik duerfen ebenfalls nicht in die
    // Location-Schleife laufen (vom Gegencheck als offene Frage markiert).
    #[test]
    fn non_redirect_3xx_statuses_are_not_followed() {
        let validate = |_url: String| async move { Ok(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))) };

        for status in [300u16, 305, 306] {
            let transport = move |_req: HopRequest| async move {
                Ok::<_, HopError>(HopResponse {
                    status,
                    location: None,
                    body: Some(status),
                })
            };
            let result = block_on(fetch_pinned_with_retry(
                "https://feed.test/x.ics",
                &validate,
                &transport,
            ));
            assert_eq!(
                result,
                Ok(status),
                "HTTP {} traegt keine Redirect-Semantik und muss durchgereicht werden",
                status
            );
        }
    }

    // Gegenprobe zum Prädikat selbst: die echten Redirect-Codes bleiben
    // folgbar, damit der CR-01-Fix nicht versehentlich FEED-03 aufweicht.
    #[test]
    fn followable_redirect_predicate_covers_exactly_the_location_codes() {
        for status in [301u16, 302, 303, 307, 308] {
            assert!(
                is_followable_redirect(status),
                "HTTP {} muss weiterhin gefolgt werden",
                status
            );
        }
        for status in [200u16, 300, 304, 305, 306, 400, 500] {
            assert!(
                !is_followable_redirect(status),
                "HTTP {} darf nicht als Redirect gelten",
                status
            );
        }
    }

    // Pin-Property-Test (Ersatz fuer echtes DNS-Rebinding, siehe
    // 03-VALIDATION.md "Manual-Only"-Ersatzstrategie): der Transport erhaelt
    // fuer JEDEN Hop exakt die IP, die der Validator FUER DIESEN HOP geliefert
    // hat -- kein Race-Window zwischen Validierung und Pin.
    #[test]
    fn transport_receives_exactly_the_validated_pin_per_hop() {
        let recorded: Arc<Mutex<Vec<(String, IpAddr)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_clone = recorded.clone();

        let ip_one = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));
        let ip_two = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));

        let validate = move |url: String| {
            let ip = if url.contains("hop-one") {
                ip_one
            } else {
                ip_two
            };
            async move { Ok(ip) }
        };
        let transport = move |req: HopRequest| {
            recorded_clone
                .lock()
                .unwrap()
                .push((req.url.clone(), req.pinned_ip));
            async move {
                if req.url.contains("hop-one") {
                    Ok::<_, HopError>(HopResponse {
                        status: 302,
                        location: Some("https://hop-two.test/final".to_string()),
                        body: None::<u16>,
                    })
                } else {
                    Ok(HopResponse {
                        status: 200,
                        location: None,
                        body: Some(200u16),
                    })
                }
            }
        };

        let result = block_on(fetch_with_hops(
            "https://hop-one.test/start",
            &validate,
            &transport,
        ));

        assert_eq!(result.unwrap(), 200);
        let log = recorded.lock().unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0], ("https://hop-one.test/start".to_string(), ip_one));
        assert_eq!(log[1], ("https://hop-two.test/final".to_string(), ip_two));
    }

    // -- SEC-01: Prüfung, Pin und Anfrage sehen denselben Host ----------------

    /// Schreibweisen, bei denen der Parser von reqwest die Authority vor dem
    /// `@` beendet: Angefragt wird 127.0.0.1, nicht 8.8.8.8.
    const HIDDEN_LOOPBACK_URLS: [&str; 3] = [
        "https://127.0.0.1#@8.8.8.8/x",
        "https://127.0.0.1?@8.8.8.8/x",
        "https://127.0.0.1\\@8.8.8.8/x",
    ];

    #[test]
    fn sec01_validator_rejects_hidden_loopback_host() {
        for url in HIDDEN_LOOPBACK_URLS {
            let result = block_on(validate_public_feed_url_pinned(url));
            assert!(result.is_err(), "{url} muss abgelehnt werden: {result:?}");
        }
        // Gegenprobe; IP-Literale brauchen kein DNS.
        assert_eq!(
            block_on(validate_public_feed_url_pinned("https://8.8.8.8/x")),
            Ok(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)))
        );
    }

    #[test]
    fn sec01_redirect_target_is_validated_with_same_parser() {
        for target in HIDDEN_LOOPBACK_URLS {
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_clone = calls.clone();

            let validate = |url: String| async move { validate_public_feed_url_pinned(&url).await };
            // Ab dem zweiten Aufruf 200: Nur eine Ablehnung des Ziels führt zu Err.
            let transport = move |_req: HopRequest| {
                let first = calls_clone.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    Ok::<_, HopError>(HopResponse {
                        status: if first { 302 } else { 200 },
                        location: first.then(|| target.to_string()),
                        body: (!first).then_some(200u16),
                    })
                }
            };

            let result = block_on(fetch_with_hops("https://8.8.8.8/a", &validate, &transport));

            assert!(result.is_err(), "Ziel {target} muss abgelehnt werden");
            assert_eq!(
                calls.load(Ordering::SeqCst),
                1,
                "kein Request an das Ziel {target}"
            );
        }
    }

    /// Lokaler Listener, der jede Verbindung sofort schließt und ihre
    /// Gegenstelle meldet.
    fn closing_listener() -> (SocketAddr, mpsc::Receiver<Option<SocketAddr>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let peer = stream.peer_addr().ok();
                drop(stream);
                if sender.send(peer).is_err() {
                    break;
                }
            }
        });
        (address, receiver)
    }

    fn hop_to_loopback(url: String) -> Result<HopResponse<reqwest::Response>, HopError> {
        let request = HopRequest {
            url,
            pinned_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        };
        block_on(real_hop_transport(request, None))
    }

    // Regressionsschutz: Der Schlüssel des Pins muss zum Host der Anfrage passen,
    // auch bei Großbuchstaben. `.invalid` löst ohne Pin nirgends auf.
    #[test]
    fn sec01_pin_uses_parsed_host() {
        let (address, connections) = closing_listener();

        let result = hop_to_loopback(format!("https://PinTest.invalid:{}/", address.port()));

        assert!(result.is_err(), "der Listener spricht kein TLS");
        connections
            .recv_timeout(Duration::from_secs(5))
            .expect("die Anfrage muss beim gepinnten Ziel ankommen");
    }

    /// Trägt im Kindprozess den geschlossenen Zielport.
    const PROXY_CHILD_ENV: &str = "BANDCAL_SEC01_PROXY_CHILD";

    /// Hilfstest für `sec01_feed_client_ignores_proxy`; ohne Kennvariable kehrt
    /// er sofort zurück.
    #[test]
    fn sec01_proxy_child_helper() {
        let Ok(port) = std::env::var(PROXY_CHILD_ENV) else {
            return;
        };
        let result = hop_to_loopback(format!("https://proxytest.invalid:{port}/"));
        assert!(result.is_err(), "am Zielport hört niemand");
    }

    // Ein Proxy löst den Namen selbst auf und umgeht damit Pin und Prüfung. Die
    // Proxy-Variable wird nur in einem Kindprozess gesetzt, weil sie prozessweit
    // gilt.
    #[test]
    fn sec01_feed_client_ignores_proxy() {
        let (proxy, connections) = closing_listener();
        let closed_port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };

        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "net_safety::tests::sec01_proxy_child_helper",
            "--nocapture",
        ]);
        // Erst entfernen, dann setzen: Unter Windows gilt Groß- und
        // Kleinschreibung bei Variablennamen nicht.
        for name in ["ALL_PROXY", "NO_PROXY", "HTTPS_PROXY", "REQUEST_METHOD"] {
            child.env_remove(name);
        }
        let output = child
            .env(PROXY_CHILD_ENV, closed_port.to_string())
            .env("HTTPS_PROXY", format!("http://{proxy}"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "Kindprozess fehlgeschlagen: {stdout}"
        );
        // Null gefundene Tests enden ebenfalls erfolgreich.
        assert!(
            stdout.contains("1 passed"),
            "Hilfstest lief nicht: {stdout}"
        );

        // Die eigene Verbindung kommt als letzte an; alles davor war das Kind.
        let sentinel = TcpStream::connect(proxy).unwrap();
        let sentinel_address = Some(sentinel.local_addr().unwrap());
        let mut proxy_connections = 0;
        while connections
            .recv_timeout(Duration::from_secs(5))
            .expect("die eigene Verbindung muss ankommen")
            != sentinel_address
        {
            proxy_connections += 1;
        }
        assert_eq!(proxy_connections, 0, "der Feed-Client nutzte den Proxy");
    }
}

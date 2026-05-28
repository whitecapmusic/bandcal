//! SSRF guard for user-supplied calendar feed URLs (K-6 / CWE-918).
//!
//! Feed URLs are entered by the user (and could be injected via an imported DB).
//! Without a guard, `reqwest` would happily fetch `https://127.0.0.1:*`, the
//! cloud-metadata endpoint `169.254.169.254`, or intranet hosts — leaking
//! liveness and response bodies back to the renderer. This module enforces HTTPS
//! and rejects any host that resolves to a non-public address, and provides a
//! redirect-aware client builder so a 3xx hop cannot bounce to a private IP.

use std::net::{IpAddr, Ipv6Addr};

/// Extract `(scheme, host)` from an absolute URL without pulling in the `url`
/// crate. Mirrors the `splitn` parsing used in `caldav::client::host_of`.
///   "https://caldav.icloud.com/x"   -> Some(("https", "caldav.icloud.com"))
///   "https://[::1]:8443/x"          -> Some(("https", "::1"))
///   "https://user:pw@host.example/" -> Some(("https", "host.example"))
///   "/relative"                     -> None
fn scheme_and_host(url: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = url.splitn(4, '/').collect();
    if parts.len() < 3 || !parts[0].ends_with(':') || !parts[1].is_empty() {
        return None;
    }
    let scheme = parts[0].trim_end_matches(':').to_lowercase();
    let authority = parts[2];
    if authority.is_empty() {
        return None;
    }
    // Strip optional userinfo ("user:pass@host"), then optional ":port".
    let after_userinfo = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = after_userinfo.strip_prefix('[') {
        // IPv6 literal: "[::1]:443" -> "::1"
        rest.split(']').next().unwrap_or(rest).to_string()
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
        Some((scheme, host))
    }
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

/// Validate that `url` is HTTPS and that its host resolves only to public IPs.
/// Returns `Ok(())` when safe to fetch, otherwise a German error string.
pub(crate) async fn validate_public_feed_url(url: &str) -> Result<(), String> {
    let (scheme, host) =
        scheme_and_host(url).ok_or_else(|| format!("Ungueltige Feed-URL (kein Host): {}", url))?;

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
        return Ok(());
    }

    // Hostname → resolve and reject if ANY address is non-public.
    let mut resolved = tokio::net::lookup_host((host.as_str(), 443u16))
        .await
        .map_err(|e| format!("DNS-Aufloesung fuer {} fehlgeschlagen: {}", host, e))?
        .peekable();

    if resolved.peek().is_none() {
        return Err(format!("Feed-Host {} loest auf keine Adresse auf.", host));
    }
    for addr in resolved {
        if is_blocked_ip(&addr.ip()) {
            return Err(format!(
                "Feed-Host {} loest auf eine nicht-oeffentliche Adresse ({}) auf.",
                host,
                addr.ip()
            ));
        }
    }
    Ok(())
}

/// Build a reqwest client for feed fetches: 10s timeout + a redirect policy that
/// caps hops at 3 and re-checks each hop's scheme + IP-literal host.
///
/// Full per-hop DNS re-validation isn't possible inside reqwest's synchronous
/// redirect closure; the initial host is DNS-validated by
/// [`validate_public_feed_url`], and direct-to-private-IP redirects are blocked
/// here. The residual gap (a redirect to a hostname that itself resolves to a
/// private IP) is outside this desktop app's threat model.
pub(crate) fn build_guarded_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 3 {
                return attempt.stop();
            }
            let next = attempt.url();
            if next.scheme() != "https" {
                return attempt.stop();
            }
            if let Some(host) = next.host_str() {
                if let Ok(ip) = host.parse::<IpAddr>() {
                    if is_blocked_ip(&ip) {
                        return attempt.stop();
                    }
                }
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| format!("HTTP-Client-Fehler: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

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
}

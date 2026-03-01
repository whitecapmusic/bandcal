//! CalDAV-specific types for iCloud calendar integration.

/// Information about a single CalDAV calendar discovered during listing.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CalendarInfo {
    /// CalDAV resource path (e.g., `/12345/calendars/ABC-DEF-GHI/`)
    pub href: String,
    /// Human-readable calendar name (falls back to "Unbenannter Kalender")
    pub display_name: String,
    /// Whether this calendar supports VEVENT components
    pub supports_vevent: bool,
    /// Calendar color from Apple extension (e.g., `#FF2D55FF`)
    pub color: Option<String>,
    /// CTag for change detection (calendar-level version tag)
    pub ctag: Option<String>,
}

/// A parsed iCloud event from a CalDAV REPORT response.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ICloudEvent {
    /// VEVENT UID from iCloud
    pub uid: String,
    /// CalDAV ETag for change detection
    pub etag: Option<String>,
    /// CalDAV resource path
    pub href: Option<String>,
    /// Event title (SUMMARY)
    pub title: String,
    /// Start datetime as ISO 8601 UTC string
    pub start_at: String,
    /// End datetime as ISO 8601 UTC string
    pub end_at: String,
    /// Event location
    pub location: Option<String>,
    /// Event description
    pub description: Option<String>,
    /// Whether this is an all-day event
    pub all_day: bool,
    /// Raw ICS data for reference
    pub raw_ics: Option<String>,
}

/// Result of the CalDAV discovery sequence (PROPFIND principal + calendar-home-set).
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscoveryResult {
    /// Principal path (e.g., `/12345/principal/`)
    pub principal_path: String,
    /// Full calendar-home URL including partition host
    /// (e.g., `https://p34-caldav.icloud.com:443/12345/calendars/`)
    pub calendar_home_url: String,
}

/// Aggregate result returned after a CalDAV sync operation.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SyncCaldavResult {
    /// Number of events successfully synced (upserted)
    pub synced: usize,
    /// Number of events deleted from cache (no longer in source)
    pub deleted: usize,
    /// Errors encountered during sync
    pub errors: Vec<String>,
}

/// Result of a CalDAV push operation.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushCaldavResult {
    pub pushed: usize,
    pub deleted: usize,
    pub errors: Vec<String>,
}

use thiserror::Error;

/// Application error type for all Tauri commands.
///
/// Implements `serde::Serialize` so errors can be returned across the IPC bridge
/// to the TypeScript frontend. The serialized form is the error's Display string.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("Database error: {0}")]
    Db(#[from] sqlx::Error),

    #[error("SMTP error: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),

    #[error("Address parse error: {0}")]
    Address(#[from] lettre::address::AddressError),

    #[error("Email build error: {0}")]
    Email(#[from] lettre::error::Error),

    /// INT-11 / D-17: an invitation was requested for a cancelled event. Its own
    /// variant so `full_sync` can skip it without comparing message texts.
    #[error("Termin ist abgesagt — es wird keine Einladung mehr verschickt")]
    EventCancelled,

    /// An invitation was requested for an event that no longer exists. Deleting
    /// is allowed while a sync sends mails, so `full_sync` skips this one too.
    #[error("Termin wurde gelöscht — es wird keine Einladung mehr verschickt")]
    EventGone,

    /// SEC-06 / D-25: Das Ziel aus der Datenbank ist auf diesem Rechner nicht
    /// bestätigt. Ohne Host und Benutzernamen.
    #[error("Der Server ist auf diesem Rechner nicht bestätigt. BandCal hat nichts gesendet. Bitte in den Einstellungen bestätigen.")]
    ServerNotConfirmed,

    /// SEC-13 / D-25: Wie [`AppError::ServerNotConfirmed`] für den Mailversand,
    /// damit die Meldung sagt, welcher Server gemeint ist.
    #[error("Der Mailserver ist auf diesem Rechner nicht bestätigt. BandCal hat nichts gesendet. Bitte in den Einstellungen unter E-Mail bestätigen.")]
    MailServerNotConfirmed,

    #[error("{0}")]
    Other(String),
}

impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        serializer.serialize_str(self.to_string().as_ref())
    }
}

/// Convenience type alias: all Tauri commands that can fail return `Result<T>`.
pub type Result<T> = std::result::Result<T, AppError>;

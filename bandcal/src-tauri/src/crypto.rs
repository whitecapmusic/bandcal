//! DPAPI-basierte Verschlüsselung für gespeicherte Zugangsdaten (CRED-01).
//!
//! Verschlüsselt/entschlüsselt SMTP-/CalDAV-Passwörter mit Windows DPAPI
//! (`CryptProtectData`/`CryptUnprotectData`) ausschließlich im **User-Scope**
//! (D-09: kein Machine-Scope-Flag gesetzt) -- nur derselbe Windows-Benutzer
//! kann den Wert wieder entschlüsseln. Der Ciphertext wird als
//! `enc:v1:<base64>` in der `settings`-Tabelle gespeichert (D-08).
//!
//! Grenzfälle:
//! - Ein leerer Klartext wird NIE verschlüsselt (D-11a) -- sonst würde die UI
//!   nach einem CalDAV-Disconnect (der `caldav_password` auf `''` setzt)
//!   fälschlich "Passwort hinterlegt" melden.
//! - Ein nicht entschlüsselbarer Ciphertext (z.B. von einem anderen Windows-
//!   Benutzer oder Rechner) liefert IMMER `Err` -- niemals einen automatischen
//!   Leerwert (D-10). Der Aufrufer darf die Quelle in diesem Fall nicht
//!   überschreiben.
//! - Ein Wert ohne `enc:v1:`-Präfix wird unverändert als Klartext
//!   durchgereicht -- Übergangsfall vor dem Startup-Sweep (Plan 04-04).

// Diese Funktionen werden erst in Plan 04-03/04-04 dieser Phase an den
// Lese-/Schreibstellen (settings.rs/caldav.rs) verdrahtet -- bis dahin sind
// sie ausserhalb der eigenen Tests ungenutzt. Der `#[allow(dead_code)]`
// entfaellt automatisch, sobald die erste Aufrufstelle entsteht.
#![allow(dead_code)]

use base64::{engine::general_purpose::STANDARD, Engine};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

/// Envelope-Präfix für DPAPI-verschlüsselte Werte (D-08).
pub const ENC_PREFIX: &str = "enc:v1:";

/// Tri-State für den Lesbarkeits-Zustand eines gespeicherten Passwortfelds (D-10).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PasswordState {
    Unset,
    Set,
    Unreadable,
}

/// Verschlüsselt `plaintext` per DPAPI (User-Scope) und liefert den Envelope
/// `enc:v1:<base64>`. Ein leerer Klartext wird NIE verschlüsselt (D-11a).
pub fn encrypt_secret(plaintext: &str) -> Result<String, String> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }

    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: plaintext.len() as u32,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();

        // D-09: kein Machine-Scope-Flag gesetzt -- ausschliesslich User-Scope.
        // CRYPTPROTECT_UI_FORBIDDEN verhindert, dass DPAPI je einen Prompt
        // aufreisst; alle optionalen Parameter (szDataDescr, pOptionalEntropy,
        // pvReserved, pPromptStruct) bleiben None.
        CryptProtectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI-Verschluesselung fehlgeschlagen: {}", e))?;

        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        // Pitfall 3 (windows-rs Issue #2787): Rueckgabewert von LocalFree ist in
        // manchen windows-rs-Versionen invertiert dokumentiert -- nur loggen,
        // niemals in eine `?`-Fehlerkette einbinden. Bytes werden VOR dem
        // LocalFree kopiert.
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut _)));

        Ok(format!("{}{}", ENC_PREFIX, STANDARD.encode(bytes)))
    }
}

/// Entschlüsselt einen gespeicherten Wert. Liefert `Ok(String::new())` für
/// einen leeren Wert, den unveränderten Klartext für einen Wert ohne
/// `enc:v1:`-Präfix (Übergangsfall), oder den entschlüsselten Klartext für
/// einen Ciphertext. Jeder Fehlschlag (Base64-Fehler, DPAPI-Fehler, ungültiges
/// UTF-8) liefert `Err(())` -- niemals ein automatischer Leerwert (D-10).
pub fn decrypt_secret(stored: &str) -> Result<String, ()> {
    if stored.is_empty() {
        return Ok(String::new());
    }

    let Some(b64) = stored.strip_prefix(ENC_PREFIX) else {
        // Uebergangsfall: Klartext, der den Startup-Sweep noch nicht
        // durchlaufen hat.
        return Ok(stored.to_string());
    };

    let Ok(bytes) = STANDARD.decode(b64) else {
        return Err(());
    };

    unsafe {
        let input = CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();

        let result = CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        );

        match result {
            Ok(()) => {
                let plain =
                    std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
                let _ = LocalFree(Some(HLOCAL(output.pbData as *mut _)));
                String::from_utf8(plain).map_err(|_| ())
            }
            // Anderer Windows-Benutzer/Rechner -> D-10: "nicht lesbar",
            // Ciphertext bleibt unangetastet in der DB, Aufrufer darf ihn nie
            // ueberschreiben.
            Err(_) => Err(()),
        }
    }
}

/// Leitet den Tri-State-Zustand eines gespeicherten Passwortfelds ab (D-10).
pub fn password_state(stored: &str) -> PasswordState {
    if stored.is_empty() {
        return PasswordState::Unset;
    }
    match decrypt_secret(stored) {
        Ok(_) => PasswordState::Set,
        Err(()) => PasswordState::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_encrypts_and_decrypts() {
        let plain = "s3cr3t-passwort";
        let ciphertext = encrypt_secret(plain).expect("encrypt should succeed");
        assert!(ciphertext.starts_with(ENC_PREFIX));
        let decrypted = decrypt_secret(&ciphertext).expect("decrypt should succeed");
        assert_eq!(decrypted, plain);

        // Umlaute
        let plain_umlaut = "Übung macht den Meister äöüß";
        let ciphertext_umlaut = encrypt_secret(plain_umlaut).expect("encrypt should succeed");
        assert!(ciphertext_umlaut.starts_with(ENC_PREFIX));
        let decrypted_umlaut = decrypt_secret(&ciphertext_umlaut).expect("decrypt should succeed");
        assert_eq!(decrypted_umlaut, plain_umlaut);

        // 4-KB-Wert
        let plain_large = "x".repeat(4096);
        let ciphertext_large = encrypt_secret(&plain_large).expect("encrypt should succeed");
        assert!(ciphertext_large.starts_with(ENC_PREFIX));
        let decrypted_large = decrypt_secret(&ciphertext_large).expect("decrypt should succeed");
        assert_eq!(decrypted_large, plain_large);
    }

    #[test]
    fn encrypt_secret_skips_empty_string() {
        let result = encrypt_secret("").expect("empty string should not error");
        assert_eq!(result, "");
    }

    #[test]
    fn decrypt_secret_passes_through_plaintext() {
        let plain = "noch-nicht-verschluesselt";
        let result = decrypt_secret(plain).expect("plaintext passthrough should succeed");
        assert_eq!(result, plain);
    }

    #[test]
    fn decrypt_secret_returns_err_on_corrupt_ciphertext() {
        let corrupt = format!("{}not-valid-base64!!!", ENC_PREFIX);
        let result = decrypt_secret(&corrupt);
        assert!(result.is_err());
        // Eingabestring bleibt unveraendert (kein In-Place-Mutieren moeglich
        // bei &str, aber die Invariante ist: kein Panic, kein partielles
        // Ergebnis).
        assert!(corrupt.starts_with(ENC_PREFIX));
    }

    #[test]
    fn password_state_maps_all_three_states() {
        assert_eq!(password_state(""), PasswordState::Unset);

        let ciphertext = encrypt_secret("geheim").expect("encrypt should succeed");
        assert_eq!(password_state(&ciphertext), PasswordState::Set);

        let corrupt = format!("{}not-valid-base64!!!", ENC_PREFIX);
        assert_eq!(password_state(&corrupt), PasswordState::Unreadable);
    }
}

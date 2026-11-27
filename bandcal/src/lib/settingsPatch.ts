import type { SettingKey, Settings } from '@/lib/api';

/**
 * Bildet einen erfolgreich gespeicherten `api.updateSetting(key, value)`-Aufruf
 * auf den Patch für den SettingsContext ab (`applyLocalSettingsPatch`).
 *
 * Die Abbildung spiegelt `update_setting_inner` (settings.rs: Zahl-Keys werden
 * als Zahl gespeichert, leere `*_last_test_at` als NULL) und `get_settings`
 * (Passwörter erscheinen im Context nur als `*_password_state`, nie im Klartext).
 *
 * Der `never`-Default im Switch sorgt dafür, dass ein neuer SettingKey ohne
 * Abbildung nicht mehr kompiliert.
 */
export function settingsPatchFor(key: SettingKey, value: string): Partial<Settings> {
  switch (key) {
    case 'smtp_port':
    case 'sidebar_collapsed':
    case 'smtp_last_test_ok':
    case 'caldav_last_test_ok':
    case 'caldav_connected':
    case 'auto_send_mail_on_sync': {
      const n = Number.parseInt(value, 10);
      return Number.isNaN(n) ? {} : { [key]: n };
    }
    case 'smtp_last_test_at':
    case 'caldav_last_test_at':
      return { [key]: value === '' ? null : value };
    case 'smtp_password':
      return { smtp_password_state: value === '' ? 'unset' : 'set' };
    case 'caldav_password':
      return { caldav_password_state: value === '' ? 'unset' : 'set' };
    case 'theme':
    case 'timezone':
    case 'organizer_name':
    case 'organizer_email':
    case 'band_name':
    case 'band_logo':
    case 'smtp_host':
    case 'smtp_user':
    case 'smtp_encryption':
    case 'caldav_url':
    case 'caldav_username':
    case 'caldav_calendar_path':
    case 'caldav_calendar_name':
    case 'caldav_server_url':
    case 'caldav_principal_path':
    case 'enabled_event_types':
      return { [key]: value };
    default: {
      const unmapped: never = key;
      return unmapped;
    }
  }
}

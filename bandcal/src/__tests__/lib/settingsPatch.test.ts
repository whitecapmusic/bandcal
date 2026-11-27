import { describe, it, expect } from 'vitest';
import { settingsPatchFor } from '@/lib/settingsPatch';

// UAT G-05-2: erfolgreiche updateSetting-Aufrufe werden typtreu in den
// SettingsContext gespiegelt (Backend-Typen: settings.rs update_setting_inner).

describe('settingsPatchFor', () => {
  it('gibt String-Keys 1:1 weiter', () => {
    expect(settingsPatchFor('smtp_host', '')).toEqual({ smtp_host: '' });
    expect(settingsPatchFor('smtp_host', 'smtp.neu.de')).toEqual({ smtp_host: 'smtp.neu.de' });
    expect(settingsPatchFor('enabled_event_types', 'gig')).toEqual({ enabled_event_types: 'gig' });
    expect(settingsPatchFor('organizer_name', 'Max')).toEqual({ organizer_name: 'Max' });
  });

  it.each([
    ['smtp_port', '587', 587],
    ['sidebar_collapsed', '1', 1],
    ['smtp_last_test_ok', '1', 1],
    ['caldav_last_test_ok', '0', 0],
    ['caldav_connected', '1', 1],
    ['auto_send_mail_on_sync', '0', 0],
  ] as const)('bildet Zahl-Key %s auf eine Zahl ab', (key, value, expected) => {
    const patch = settingsPatchFor(key, value);
    expect(patch).toEqual({ [key]: expected });
    expect(typeof (patch as Record<string, unknown>)[key]).toBe('number');
  });

  it('liefert für nicht parsebare Zahl-Werte ein leeres Objekt (kein NaN im Context)', () => {
    expect(settingsPatchFor('smtp_port', 'abc')).toEqual({});
    expect(settingsPatchFor('smtp_port', '')).toEqual({});
    expect(settingsPatchFor('sidebar_collapsed', 'x')).toEqual({});
  });

  it('bildet leere *_last_test_at auf null ab, ISO-Strings bleiben Strings', () => {
    expect(settingsPatchFor('smtp_last_test_at', '')).toEqual({ smtp_last_test_at: null });
    expect(settingsPatchFor('caldav_last_test_at', '')).toEqual({ caldav_last_test_at: null });
    expect(settingsPatchFor('smtp_last_test_at', '2026-11-27T10:00:00.000Z')).toEqual({
      smtp_last_test_at: '2026-11-27T10:00:00.000Z',
    });
  });

  it('legt Passwörter nie im Klartext in den Context, nur den Zustand', () => {
    const smtp = settingsPatchFor('smtp_password', 'geheim');
    expect(smtp).toEqual({ smtp_password_state: 'set' });
    expect(smtp).not.toHaveProperty('smtp_password');
    expect(JSON.stringify(smtp)).not.toContain('geheim');

    expect(settingsPatchFor('smtp_password', '')).toEqual({ smtp_password_state: 'unset' });

    const caldav = settingsPatchFor('caldav_password', 'geheim');
    expect(caldav).toEqual({ caldav_password_state: 'set' });
    expect(caldav).not.toHaveProperty('caldav_password');
    expect(settingsPatchFor('caldav_password', '')).toEqual({ caldav_password_state: 'unset' });
  });
});

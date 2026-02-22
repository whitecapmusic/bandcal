import { invoke } from '@tauri-apps/api/core';

export interface Settings {
  id: number;
  theme: string;
  timezone: string;
  organizer_name: string;
  organizer_email: string;
  smtp_host: string;
  smtp_port: number;
  smtp_user: string;
  smtp_password: string;
  smtp_encryption: string;
  smtp_last_test_at: string | null;
  smtp_last_test_ok: number;
  sidebar_collapsed: number;
}

export const api = {
  getSettings: () => invoke<Settings>('get_settings'),
  updateSetting: (key: string, value: string) =>
    invoke('update_setting', { key, value }),
  sendTestEmail: (recipient: string) =>
    invoke<string>('send_test_email', { recipient }),
};

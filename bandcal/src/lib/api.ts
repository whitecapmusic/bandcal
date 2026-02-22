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

export interface Member {
  id: number;
  name: string;
  email: string;
  role: 'Manager' | 'Musiker' | 'Crew';
  instrument: string | null;
  tags: string | null; // JSON string '["tag1","tag2"]'
  active: number;      // 0 | 1
  created_at: string;
  updated_at: string;
}

export interface MemberFeed {
  id: number;
  member_id: number;
  url: string;
  label: string;
  enabled: number;     // 0 | 1
  last_synced_at: string | null;
  event_count: number | null;
  last_error: string | null;
}

export interface FeedValidationResult {
  url: string;
  event_count: number;
  converted: boolean;
}

export function parseTags(tags: string | null): string[] {
  if (!tags) return [];
  try { return JSON.parse(tags); } catch { return []; }
}

export const api = {
  getSettings: () => invoke<Settings>('get_settings'),
  updateSetting: (key: string, value: string) =>
    invoke('update_setting', { key, value }),
  sendTestEmail: (recipient: string) =>
    invoke<string>('send_test_email', { recipient }),

  // Member commands
  listMembers: (): Promise<Member[]> =>
    invoke('list_members'),
  createMember: (
    name: string,
    email: string,
    role: string,
    instrument?: string,
    tags?: string,
  ): Promise<number> =>
    invoke('create_member', { name, email, role, instrument, tags }),
  updateMember: (
    id: number,
    name: string,
    email: string,
    role: string,
    instrument?: string,
    tags?: string,
  ): Promise<void> =>
    invoke('update_member', { id, name, email, role, instrument, tags }),
  toggleMemberActive: (id: number, active: boolean): Promise<void> =>
    invoke('toggle_member_active', { id, active }),

  // Feed commands
  // NOTE: Tauri v2 maps camelCase JS keys → snake_case Rust params automatically.
  validateFeed: (url: string): Promise<FeedValidationResult> =>
    invoke('validate_feed', { url }),
  addMemberFeed: (memberId: number, url: string, label: string): Promise<number> =>
    invoke('add_member_feed', { memberId, url, label }),
  listMemberFeeds: (memberId: number): Promise<MemberFeed[]> =>
    invoke('list_member_feeds', { memberId }),
  toggleMemberFeed: (feedId: number, enabled: boolean): Promise<void> =>
    invoke('toggle_member_feed', { feedId, enabled }),
  deleteMemberFeed: (feedId: number): Promise<void> =>
    invoke('delete_member_feed', { feedId }),
};

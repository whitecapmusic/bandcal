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

export type EventType = 'Gig' | 'Probe' | 'Meeting' | 'Sonstiges';
export type EventStatus = 'TENTATIVE' | 'CONFIRMED' | 'CANCELLED';

export const EVENT_TYPE_COLORS: Record<EventType, string> = {
  Gig: '#8B5CF6',
  Probe: '#10B981',
  Meeting: '#F59E0B',
  Sonstiges: '#6B7280',
};

export const STATUS_COLORS: Record<EventStatus, string> = {
  TENTATIVE: '#EAB308',
  CONFIRMED: '#22C55E',
  CANCELLED: '#EF4444',
};

export const STATUS_LABELS: Record<EventStatus, string> = {
  TENTATIVE: 'Option',
  CONFIRMED: 'Bestätigt',
  CANCELLED: 'Abgesagt',
};

export const EVENT_TYPE_LABELS: Record<EventType, string> = {
  Gig: 'Gig',
  Probe: 'Probe',
  Meeting: 'Meeting',
  Sonstiges: 'Sonstiges',
};

export interface BandEvent {
  id: number;
  uid: string;
  title: string;
  start_at: string;
  end_at: string;
  location: string | null;
  description: string | null;
  event_type: EventType;
  status: EventStatus;
  sequence: number;
  created_at: string;
  updated_at: string;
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

  // Event commands
  listEvents: (): Promise<BandEvent[]> => invoke('list_events'),
  createEvent: (
    title: string, startAt: string, endAt: string,
    location: string | null, description: string | null,
    eventType: string, status: string, recipientIds: number[],
  ): Promise<number> =>
    invoke('create_event', { title, startAt, endAt, location, description, eventType, status, recipientIds }),
  updateEvent: (
    id: number, title: string, startAt: string, endAt: string,
    location: string | null, description: string | null,
    eventType: string, status: string, recipientIds: number[],
  ): Promise<void> =>
    invoke('update_event', { id, title, startAt, endAt, location, description, eventType, status, recipientIds }),
  updateEventStatus: (id: number, status: string): Promise<void> =>
    invoke('update_event_status', { id, status }),
  getEventMembers: (eventId: number): Promise<number[]> =>
    invoke('get_event_members', { eventId }),
  deleteEvent: (id: number): Promise<void> =>
    invoke('delete_event', { id }),
};

import type {
  Settings,
  Member,
  BandEvent,
  Blocker,
  ConflictInfo,
  EventSendStatus,
} from '@/lib/api';

export const mockSettings: Settings = {
  id: 1,
  theme: 'dark',
  timezone: 'Europe/Berlin',
  organizer_name: 'Test Organizer',
  organizer_email: 'organizer@testband.de',
  band_name: 'Test Band',
  smtp_host: 'smtp.testband.de',
  smtp_port: 587,
  smtp_user: 'smtp@testband.de',
  smtp_password_state: 'set',
  smtp_encryption: 'STARTTLS',
  smtp_last_test_at: null,
  smtp_last_test_ok: 0,
  sidebar_collapsed: 0,
  caldav_url: '',
  caldav_username: '',
  caldav_password_state: 'unset',
  caldav_calendar_path: '',
  caldav_calendar_name: '',
  caldav_blocker_calendar_path: '',
  caldav_blocker_calendar_name: '',
  caldav_server_url: '',
  caldav_principal_path: '',
  caldav_last_test_at: null,
  caldav_last_test_ok: 0,
  caldav_connected: 0,
  band_logo: '',
  enabled_event_types: 'gig,probe',
  auto_send_mail_on_sync: 1,
  caldav_server: {
    state: 'confirmed',
    entered: 'https://caldav.icloud.com',
    home: 'https://p01-caldav.icloud.com',
    entered_confirmed: true,
    session_only: false,
  },
  smtp_server: {
    state: 'confirmed',
    host: 'smtp.testband.de',
    port: 587,
    encryption: 'STARTTLS',
    host_valid: true,
    session_only: false,
  },
};

export const mockMember: Member = {
  id: 1,
  name: 'Max Mustermann',
  email: 'max@testband.de',
  role: 'Musiker',
  instrument: 'Gitarre',
  tags: '["Rock"]',
  active: 1,
  created_at: '2026-01-01T10:00:00.000Z',
  updated_at: '2026-01-15T14:30:00.000Z',
};

export const mockMemberManager: Member = {
  id: 2,
  name: 'Lisa Bandleader',
  email: 'lisa@testband.de',
  role: 'Manager',
  instrument: null,
  tags: null,
  active: 1,
  created_at: '2026-01-01T10:00:00.000Z',
  updated_at: '2026-01-15T14:30:00.000Z',
};

export const mockEvent: BandEvent = {
  id: 1,
  uid: '550e8400-e29b-41d4-a716-446655440000',
  title: 'Bandprobe',
  start_at: '2026-03-15T19:00:00.000Z',
  end_at: '2026-03-15T21:00:00.000Z',
  location: 'Proberaum',
  description: 'Setlist durchgehen',
  manager_notes: null,
  all_day: 0,
  event_type: 'Probe',
  status: 'TENTATIVE',
  sequence: 0,
  created_at: '2026-03-01T10:00:00.000Z',
  updated_at: '2026-03-01T10:00:00.000Z',
};

export const mockBlocker: Blocker = {
  id: 1,
  member_id: 1,
  start_at: '2026-03-20T00:00:00.000Z',
  end_at: '2026-03-27T23:59:59.000Z',
  title: 'Urlaub',
  note: 'Familienurlaub',
  manager_notes: null,
  all_day: 1,
  feed_uid: null,
  source: 'manual',
  recurrence_group_id: null,
  created_at: '2026-03-01T10:00:00.000Z',
  deletable: 1,
};

export const mockConflict: ConflictInfo = {
  memberId: 1,
  memberName: 'Max Mustermann',
  blockerTitle: 'Urlaub',
};

export const mockSendStatus: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  recipients: [],
  method: null,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
};

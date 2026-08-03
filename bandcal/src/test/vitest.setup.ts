import { afterEach, beforeAll, vi } from 'vitest';
import { cleanup } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { randomFillSync } from 'crypto';

// WebCrypto polyfill for jsdom (needed for uuid generation etc.)
beforeAll(() => {
  Object.defineProperty(window, 'crypto', {
    value: {
      getRandomValues: (buffer: Buffer) => randomFillSync(buffer),
    },
  });
});

// Global Tauri IPC mock — intercepts all invoke() calls with realistic defaults
beforeAll(() => {
  mockIPC((cmd: string) => {
    switch (cmd) {
      case 'get_settings':
        return {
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
          caldav_server_url: '',
          caldav_principal_path: '',
          caldav_last_test_at: null,
          caldav_last_test_ok: 0,
          caldav_connected: 0,
          band_logo: '',
        };
      case 'list_members':
        return [];
      case 'list_events':
        return [];
      case 'list_blockers':
        return [];
      case 'check_conflicts':
        return [];
      case 'get_conflicts_for_events':
        return [];
      case 'get_event_send_status':
        return {
          last_sent_at: null,
          has_pending_update: false,
          recipients: [],
          method: null,
        };
      case 'get_dashboard_stats':
        return { total: 0, options: 0, negotiating: 0, confirmed: 0, cancelled: 0 };
      case 'create_event':
        return 1;
      case 'update_event':
        return null;
      case 'delete_event':
        return null;
      case 'create_blocker':
        return null;
      case 'update_blocker':
        return null;
      case 'forward_icloud_event':
        return null;
      default:
        return null;
    }
  });
});

// Cleanup after each test
afterEach(() => {
  cleanup();
  clearMocks();
});

// Suppress React Router console warnings in tests
vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);

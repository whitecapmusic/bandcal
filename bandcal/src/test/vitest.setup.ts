import { afterEach, beforeAll, beforeEach, vi } from 'vitest';
import { cleanup, configure } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { mockIPC, clearMocks } from '@tauri-apps/api/mocks';
import { randomFillSync } from 'crypto';
import { mockSettings } from '@/__tests__/fixtures/fixtures';

// Eine Rollen-Abfrage auf einer ganzen Seite dauert in jsdom bis zu einer Sekunde, unter Last
// mehr. Mit den üblichen 1000 ms bleibt `findBy…` dann nur ein einziger Versuch.
configure({ asyncUtilTimeout: 5000 });

// WebCrypto polyfill for jsdom (needed for uuid generation etc.)
beforeAll(() => {
  Object.defineProperty(window, 'crypto', {
    value: {
      getRandomValues: (buffer: Buffer) => randomFillSync(buffer),
    },
  });
});

// Global Tauri IPC mock — intercepts all invoke() calls with realistic defaults.
// IN-05: re-registered in beforeEach (not beforeAll), because the afterEach
// clearMocks() below wipes window.__TAURI_INTERNALS__ after every test --
// leaving it in beforeAll broke IPC for every test after the first in a file.
beforeEach(() => {
  mockIPC((cmd: string) => {
    switch (cmd) {
      case 'get_settings':
        return mockSettings;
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
          has_sent_request: false,
          has_current_recipient: false,
          has_pending_member: false,
        };
      case 'get_dashboard_stats':
        return { total: 0, options: 0, negotiating: 0, confirmed: 0, cancelled: 0 };
      case 'create_event':
        return { id: 1, skippedMemberIds: [] };
      case 'update_event':
        return { kind: 'saved', sequence: 1, skippedMemberIds: [] };
      case 'delete_event':
        return null;
      case 'create_blocker':
        return null;
      case 'update_blocker':
        return null;
      case 'delete_blocker':
        return [];
      case 'restore_blockers':
        return { restored: 0, skippedMemberIds: [] };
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

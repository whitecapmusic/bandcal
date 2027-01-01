import { afterEach, describe, expect, it } from 'vitest';
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks';
import { api } from '@/lib/api';

// D-39: Das Backend nimmt `expected_sequence` als `Option`. Ein falsch benanntes Feld schaltete
// den Vergleich still ab, ohne Fehler auf einer der beiden Seiten. Darum hier das echte `api` bis
// zum IPC-Aufruf; die Rust-Seite sichert `send_event_invitation_names_expected_sequence`.
describe('api.sendEventInvitation: Aufruf von send_event_invitation', () => {
  afterEach(() => {
    clearMocks();
  });

  async function payloadOf(call: () => Promise<unknown>) {
    const calls: [string, unknown][] = [];
    mockIPC((cmd, payload) => {
      calls.push([cmd, payload]);
      return null;
    });
    await call();
    return calls;
  }

  it('schickt die erwartete Sequenz als `expectedSequence`', async () => {
    const calls = await payloadOf(() => api.sendEventInvitation(5, 3));

    expect(calls).toStrictEqual([['send_event_invitation', { eventId: 5, expectedSequence: 3 }]]);
  });

  it('schickt ohne Erwartung `null`, nicht `undefined`', async () => {
    const calls = await payloadOf(() => api.sendEventInvitation(5));

    expect(calls).toStrictEqual([
      ['send_event_invitation', { eventId: 5, expectedSequence: null }],
    ]);
  });
});

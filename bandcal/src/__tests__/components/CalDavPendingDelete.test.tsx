import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { mockIPC } from '@tauri-apps/api/mocks';
import { CalDavSection } from '@/components/settings/CalDavSection';
import {
  PENDING_DELETE_ABORTED,
  resetPendingDeletesForTests,
  scheduleEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { resetUntrustedHosts } from '@/lib/untrustedHosts';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import type { Settings } from '@/lib/api';

// UX-13, D-04, D-36, D-39, G4: Kein iCloud-Weg der Einstellungen überholt eine
// ausstehende Löschung. Echter Store, gemockt ist nur die IPC-Ebene.

const mockToast = vi.hoisted(() =>
  Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    warning: vi.fn(),
    custom: vi.fn(),
  }),
);

vi.mock('sonner', () => ({ toast: mockToast }));

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    applyLocalSettingsPatch: vi.fn(),
    refreshSettings: vi.fn(),
  }),
}));

const EVENT = { id: 1, uid: 'uid-1', title: 'Sommerfest' };
const STORE_MESSAGE = 'Termin konnte nicht gelöscht werden: Gesperrt';

const RESPONSES: Record<string, unknown> = {
  get_db_path: { path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false },
  list_events: [{ ...EVENT, sequence: 0, updated_at: '2026-03-01T10:00:00.000Z' }],
  reveal_password: 'app-specific-password',
  update_setting: null,
  test_caldav_connection: {
    calendars: [
      { href: '/cal/band/', displayName: 'Bandkalender', color: null, supportsVevent: true },
    ],
    remainingEventCopies: 0,
  },
  select_caldav_calendar: { syncWarning: null },
  select_caldav_blocker_calendar: { remaining: 0 },
  disconnect_caldav: { remaining: 0 },
  push_events_to_caldav: { pushed: 0, deleted: 0, errors: [] },
  push_blockers_to_caldav: { pushed: 0, deleted: 0, errors: [] },
};

let responses: Record<string, unknown> = {};
/** Alle IPC-Befehle in Aufrufreihenfolge. */
let calls: string[] = [];
let deleteEvent: () => Promise<unknown>;

const count = (command: string) => calls.filter((c) => c === command).length;

const notConnected: Settings = {
  ...mockSettings,
  caldav_connected: 0,
  caldav_username: 'test@icloud.com',
  caldav_password_state: 'set',
};
const connected: Settings = {
  ...notConnected,
  caldav_connected: 1,
  caldav_calendar_name: 'Bandkalender',
};

function renderSection(settings: Settings) {
  render(<CalDavSection settings={settings} onRefresh={vi.fn()} />);
}

const button = (name: string | RegExp) => screen.getByRole('button', { name });

/** Tippt in ein Anmeldefeld; ausgelöst wird das Speichern erst durch das Verlassen. */
function typeInto(label: string, value: string): HTMLElement {
  const input = screen.getByLabelText(label);
  fireEvent.change(input, { target: { value } });
  return input;
}

/** Lädt die Kalenderliste über einen Weg ohne Löschungs-Wartezeit und wählt den Kalender. */
async function pickCalendar(openButton: string) {
  renderSection(connected);
  fireEvent.click(button(openButton));
  fireEvent.click(await screen.findByRole('radio'));
}

interface Path {
  name: string;
  command: string;
  /** Stellt alles bis unmittelbar vor den Auslöser her. */
  prepare: () => Promise<HTMLElement>;
  trigger: (element: HTMLElement) => void;
  /** IPC-Befehle des Wegs, wenn nichts aussteht. */
  plain: string[];
}

const click = (element: HTMLElement) => fireEvent.click(element);
const blur = (element: HTMLElement) => fireEvent.blur(element);

function field(name: string, label: string, value: string): Path {
  return {
    name,
    command: 'update_setting',
    prepare: () => {
      renderSection(notConnected);
      return Promise.resolve(typeInto(label, value));
    },
    trigger: blur,
    plain: ['update_setting'],
  };
}

const FIELDS: Path[] = [
  field('Server speichern', 'CalDAV-URL', 'https://caldav.example.org'),
  field('Benutzername speichern', 'Benutzername (Apple-ID E-Mail)', 'neu@icloud.com'),
];

const ABORT_BUTTONS: Path[] = [
  {
    name: 'Verbindung testen',
    command: 'test_caldav_connection',
    prepare: () => {
      renderSection(notConnected);
      return Promise.resolve(button('Verbindung testen'));
    },
    trigger: click,
    plain: ['reveal_password', 'test_caldav_connection'],
  },
  {
    name: 'Bandkalender wechseln',
    command: 'select_caldav_calendar',
    prepare: async () => {
      await pickCalendar('Kalender wechseln');
      return button('Bandkalender wechseln');
    },
    trigger: click,
    plain: ['select_caldav_calendar'],
  },
  {
    name: 'Trennen',
    command: 'disconnect_caldav',
    prepare: () => {
      renderSection(connected);
      fireEvent.click(button('Verbindung trennen'));
      return Promise.resolve(button('Trennen'));
    },
    trigger: click,
    plain: ['disconnect_caldav'],
  },
  {
    name: 'Sperrtermin-Kalender verbinden',
    command: 'select_caldav_blocker_calendar',
    prepare: async () => {
      await pickCalendar('Kalender auswählen');
      return button('Sperrtermin-Kalender verbinden');
    },
    trigger: click,
    plain: ['select_caldav_blocker_calendar'],
  },
];

const PUSH_BUTTONS: Path[] = [
  {
    name: 'Events synchronisieren',
    command: 'push_events_to_caldav',
    prepare: () => {
      renderSection(connected);
      return Promise.resolve(button('Events synchronisieren'));
    },
    trigger: click,
    plain: ['push_events_to_caldav'],
  },
  {
    name: 'Sperrtermine synchronisieren',
    command: 'push_blockers_to_caldav',
    prepare: () => {
      renderSection({ ...connected, caldav_blocker_calendar_name: 'Sperrtermine' });
      return Promise.resolve(button('Sperrtermine synchronisieren'));
    },
    trigger: click,
    plain: ['push_blockers_to_caldav'],
  },
];

const BUTTONS = [...ABORT_BUTTONS, ...PUSH_BUTTONS];
const ALL = [...FIELDS, ...BUTTONS];

/** Erst nach `prepare` ausblenden: Sonst wartet schon ein früherer Weg auf die Löschung. */
async function hideEvent() {
  await act(async () => {
    expect(await scheduleEventDelete(EVENT)).toBe(true);
  });
  calls = [];
}

/** `delete_event` hängt, bis der Test es freigibt. */
function holdDelete(): () => Promise<void> {
  let release: () => void = () => {};
  const pending = new Promise<null>((resolve) => {
    release = () => resolve(null);
  });
  deleteEvent = () => pending;
  return async () => {
    await act(async () => {
      release();
      await pending;
    });
  };
}

/** `delete_event` lehnt ab, mit dem reinen Text wie ein Tauri-Befehl. */
function refuseDelete() {
  // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
  deleteEvent = () => Promise.reject('Gesperrt');
}

/** Lässt alle schon anstehenden Fortsetzungen laufen. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  resetUntrustedHosts();
  calls = [];
  responses = { ...RESPONSES };
  deleteEvent = () => Promise.resolve(null);
  mockIPC((cmd: string) => {
    calls.push(cmd);
    if (cmd === 'delete_event') return deleteEvent();
    if (cmd in responses) return responses[cmd];
    throw new Error(`unerwarteter invoke im Test: ${cmd}`);
  });
});

afterEach(() => {
  resetPendingDeletesForTests();
});

describe('CalDavSection: Antworten über die IPC-Grenze (D-33)', () => {
  const twoCopies =
    '2 Einträge gelöschter oder abgesagter Termine stehen noch im bisherigen iCloud-Kalender. Bitte dort bei Bedarf von Hand entfernen.';

  function expectWarning(title: string) {
    return waitFor(() =>
      expect(mockToast.warning).toHaveBeenCalledWith(title, {
        description: twoCopies,
        duration: Infinity,
      }),
    );
  }

  it('liest remainingEventCopies beim Trennen', async () => {
    responses.disconnect_caldav = { removed: 0, remaining: 0, remainingEventCopies: 2 };
    renderSection(connected);
    fireEvent.click(button('Verbindung trennen'));
    fireEvent.click(button('Trennen'));

    await expectWarning('iCloud-Kalender getrennt');
  });

  it('liest remainingEventCopies beim Verbindungstest', async () => {
    responses.test_caldav_connection = { calendars: [], remainingEventCopies: 2 };
    renderSection(notConnected);
    fireEvent.click(button('Verbindung testen'));

    await expectWarning('iCloud-Konto gewechselt');
  });

  it('liest die Zahl von update_setting beim Speichern', async () => {
    responses.update_setting = 2;
    renderSection(notConnected);
    fireEvent.blur(typeInto('Benutzername (Apple-ID E-Mail)', 'neu@icloud.com'));

    await expectWarning('iCloud-Konto gewechselt');
  });
});

describe('CalDavSection wartet auf ausstehende Löschungen', () => {
  it.each(ALL)('$name: delete_event läuft vor dem Befehl', async (path) => {
    const release = holdDelete();
    const element = await path.prepare();
    await hideEvent();

    path.trigger(element);
    await settle();
    expect(count('delete_event')).toBe(1);
    expect(count(path.command)).toBe(0);

    await release();
    await waitFor(() => expect(count(path.command)).toBe(1));
    expect(calls.indexOf('delete_event')).toBeLessThan(calls.indexOf(path.command));
  });

  it.each(BUTTONS)(
    '$name: ab dem ersten Klick gesperrt, Doppelklick löst genau einen Aufruf aus',
    async (path) => {
      const release = holdDelete();
      const element = await path.prepare();
      await hideEvent();

      path.trigger(element);
      expect(element).toBeDisabled();
      path.trigger(element);
      await settle();
      expect(element).toBeDisabled();
      expect(count(path.command)).toBe(0);

      await release();
      await waitFor(() => expect(count(path.command)).toBe(1));
      await settle();
      expect(count(path.command)).toBe(1);
      expect(count('delete_event')).toBe(1);
    },
  );

  it('Sperrtermin-Kalender verbinden: „Abbrechen“ ist gesperrt, solange die Aktion läuft', async () => {
    const release = holdDelete();
    await pickCalendar('Kalender auswählen');
    expect(button('Abbrechen')).toBeEnabled();
    await hideEvent();

    fireEvent.click(button('Sperrtermin-Kalender verbinden'));
    expect(button('Abbrechen')).toBeDisabled();

    await release();
    await waitFor(() => expect(count('select_caldav_blocker_calendar')).toBe(1));
  });

  it.each(ABORT_BUTTONS)(
    '$name: scheitert die Löschung, läuft der Befehl nicht und der Grund steht da',
    async (path) => {
      refuseDelete();
      const element = await path.prepare();
      await hideEvent();

      path.trigger(element);

      await waitFor(() =>
        expect(mockToast.error).toHaveBeenCalledWith(PENDING_DELETE_ABORTED, {
          duration: Infinity,
        }),
      );
      expect(mockToast.error).toHaveBeenCalledWith(STORE_MESSAGE, expect.anything());
      expect(count(path.command)).toBe(0);
      await waitFor(() => expect(element).toBeEnabled());
    },
  );

  it.each(FIELDS)(
    '$name: nach Ablehnung steht der Grund am Feld, das nächste Verlassen speichert',
    async (path) => {
      refuseDelete();
      const element = await path.prepare();
      await hideEvent();

      path.trigger(element);

      expect(await screen.findByText(PENDING_DELETE_ABORTED)).toBeInTheDocument();
      expect(count(path.command)).toBe(0);
      expect(element).not.toHaveAttribute('readonly');

      path.trigger(element);

      await waitFor(() => expect(count(path.command)).toBe(1));
      await waitFor(() =>
        expect(screen.queryByText(PENDING_DELETE_ABORTED)).not.toBeInTheDocument(),
      );
    },
  );

  it.each(PUSH_BUTTONS)(
    '$name: läuft auch nach einer gescheiterten Löschung, mit Meldung aus dem Store',
    async (path) => {
      refuseDelete();
      const element = await path.prepare();
      await hideEvent();

      path.trigger(element);

      await waitFor(() => expect(count(path.command)).toBe(1));
      expect(mockToast.error).toHaveBeenCalledWith(STORE_MESSAGE, expect.anything());
      expect(mockToast.error).not.toHaveBeenCalledWith(PENDING_DELETE_ABORTED, expect.anything());
      await waitFor(() => expect(element).toBeEnabled());
    },
  );

  it.each(ALL)('$name: ohne ausstehende Löschung keine zusätzlichen IPC-Aufrufe', async (path) => {
    const element = await path.prepare();
    calls = [];

    path.trigger(element);

    await waitFor(() => expect(count(path.command)).toBe(1));
    await settle();
    expect(calls).toEqual(path.plain);
  });

  it('Verbindung testen mit leerem Feld löst keine Löschung aus', async () => {
    renderSection({ ...notConnected, caldav_password_state: 'set' });
    responses.reveal_password = '';
    await hideEvent();

    fireEvent.click(button('Verbindung testen'));
    await settle();

    expect(calls).toEqual(['reveal_password']);
  });
});

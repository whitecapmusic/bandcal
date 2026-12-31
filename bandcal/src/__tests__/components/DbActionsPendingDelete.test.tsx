/**
 * UX-13 Naht-Test (D-04, D-36, D-39): echte Einstellungs-Abschnitte, echter
 * Store für ausstehende Löschungen. Gemockt wird nur invoke().
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, act, fireEvent, waitFor, within } from '@testing-library/react';
import { BackupSection } from '@/components/settings/BackupSection';
import { DatabasePathSection } from '@/components/settings/DatabasePathSection';
import { FactoryResetSection } from '@/components/settings/FactoryResetSection';
import {
  PENDING_DELETE_ABORTED,
  isEventHidden,
  resetPendingDeletesForTests,
  scheduleEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockEvent } from '@/__tests__/fixtures/fixtures';

const DB_PATH = 'C:/test/bandcal.sqlite';
const CHANGED_KEY = 'bandcal:dbPathChanged';
const ADOPTED_KEY = 'bandcal:dbPathAdoptedFrom';

const { calls, handlers, mockToast } = vi.hoisted(() => ({
  calls: [] as string[],
  handlers: {} as Record<string, () => Promise<unknown>>,
  mockToast: Object.assign(vi.fn(), {
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    dismiss: vi.fn(),
  }),
}));

vi.mock('@tauri-apps/api/core', async (importOriginal) => {
  const original = await importOriginal<typeof import('@tauri-apps/api/core')>();
  return {
    ...original,
    invoke: (cmd: string): Promise<unknown> => {
      calls.push(cmd);
      const handler = handlers[cmd];
      return handler ? handler() : Promise.reject(new Error(`unerwarteter invoke im Test: ${cmd}`));
    },
  };
});

vi.mock('sonner', () => ({ toast: mockToast }));

const resolves = (value: unknown) => () => Promise.resolve(value);
const rejects = (reason: unknown) => () => Promise.reject(reason as Error);

/** Befehl, der erst auf Zuruf antwortet. */
function hang(cmd: string) {
  let resolve!: (value: unknown) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  handlers[cmd] = () => promise;
  return {
    resolve: (value: unknown = null) => act(() => Promise.resolve(resolve(value))),
    reject: (reason: unknown) => act(() => Promise.resolve(reject(reason))),
  };
}

const count = (cmd: string) => calls.filter((c) => c === cmd).length;

/** Alle schon angestoßenen Promise-Ketten auslaufen lassen. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

const button = (name: string | RegExp) => screen.getByRole('button', { name });
const inDialog = (name: string) =>
  within(screen.getByRole('alertdialog')).getByRole('button', { name });

async function renderBackup() {
  render(<BackupSection />);
  await screen.findByRole('button', { name: /Sicherung vom .* wiederherstellen/ });
}

async function renderPath() {
  render(<DatabasePathSection />);
  await screen.findByText(DB_PATH);
}

async function openConflictDialog() {
  handlers.change_db_path = resolves({ folder: 'D:\\Geteilt\\Band' });
  await renderPath();
  fireEvent.click(button('Speicherort ändern'));
  await screen.findByText('Datenbank bereits vorhanden');
}

interface Action {
  name: string;
  cmd: string;
  /** Klickweg bis vor den auslösenden Klick; liefert den Knopf dafür. */
  open: () => Promise<HTMLElement>;
  /** Befehle, die der Klick ohne ausstehende Löschung wie bisher auslöst. */
  ipc: string[];
}

const ACTIONS: Action[] = [
  {
    name: 'Export',
    cmd: 'export_database',
    ipc: ['export_database'],
    open: async () => {
      await renderBackup();
      return button('Sicherung erstellen');
    },
  },
  {
    name: 'Import',
    cmd: 'import_database',
    ipc: ['import_database'],
    open: async () => {
      await renderBackup();
      fireEvent.click(button('Wiederherstellen'));
      return inDialog('Wiederherstellen');
    },
  },
  {
    name: 'Wiederherstellen',
    cmd: 'restore_backup',
    ipc: ['restore_backup'],
    open: async () => {
      await renderBackup();
      fireEvent.click(button(/Sicherung vom .* wiederherstellen/));
      return inDialog('Wiederherstellen');
    },
  },
  {
    name: 'Speicherortwechsel',
    cmd: 'change_db_path',
    ipc: ['change_db_path'],
    open: async () => {
      await renderPath();
      return button('Speicherort ändern');
    },
  },
  {
    name: 'Übernehmen',
    cmd: 'apply_db_path_change',
    ipc: ['apply_db_path_change'],
    open: async () => {
      await openConflictDialog();
      return button('Vorhandene Datenbank übernehmen');
    },
  },
  {
    name: 'Überschreiben',
    cmd: 'apply_db_path_change',
    ipc: ['apply_db_path_change'],
    open: async () => {
      await openConflictDialog();
      return button('Überschreiben');
    },
  },
  {
    name: 'Pfad-Reset',
    cmd: 'reset_db_path',
    ipc: ['reset_db_path'],
    open: async () => {
      handlers.get_db_path = resolves({ path: DB_PATH, isNetwork: false, isCustom: true });
      await renderPath();
      fireEvent.click(await screen.findByRole('button', { name: 'Auf Standard zurücksetzen' }));
      return inDialog('Zurücksetzen');
    },
  },
  {
    name: 'Werksreset',
    cmd: 'factory_reset',
    ipc: ['factory_reset', 'restart_app'],
    open: async () => {
      render(<FactoryResetSection />);
      fireEvent.click(button('Zurücksetzen'));
      fireEvent.change(await screen.findByLabelText(/RESET.*eintippen/i), {
        target: { value: 'RESET' },
      });
      return button('App zurücksetzen');
    },
  },
];

const byName = (name: string) => ACTIONS.find((a) => a.name === name)!;

/** Blendet `mockEvent` mit laufender Frist aus. */
async function scheduleDelete() {
  await act(async () => {
    expect(await scheduleEventDelete(mockEvent)).toBe(true);
  });
}

/** Merker eines früheren Laufs; mit abgelehntem `list_events` ist er nicht prüfbar. */
function seedUnreadableMarker() {
  resetPendingDeletesForTests();
  localStorage.setItem(
    'bandcal-pending-deletes',
    JSON.stringify([
      {
        dbPath: DB_PATH,
        id: mockEvent.id,
        uid: mockEvent.uid,
        title: mockEvent.title,
        sequence: mockEvent.sequence,
        updatedAt: mockEvent.updated_at,
      },
    ]),
  );
  return hang('list_events');
}

const errorToasts = () => JSON.stringify(mockToast.error.mock.calls);

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  calls.length = 0;
  Object.keys(handlers).forEach((key) => delete handlers[key]);
  Object.assign(handlers, {
    get_db_path: resolves({ path: DB_PATH, isNetwork: false, isCustom: false }),
    list_events: resolves([mockEvent]),
    delete_event: resolves(null),
    get_startup_status: resolves({
      fallbackActive: false,
      requestedPath: null,
      credentialsUnreadable: false,
      fallbackReason: null,
    }),
    list_backups: resolves({
      dbIsCustom: false,
      directory: 'C:/test',
      entries: [{ path: 'C:/test/a.bak', createdAt: '2026-01-02T10:00:00Z', sizeBytes: 1024 }],
    }),
    get_reset_counts: resolves({
      members: 0,
      events: 0,
      blockers: 0,
      feeds: 0,
      icloudEvents: 0,
      icloudEventForwards: 0,
      eventSendLog: 0,
    }),
    get_reset_files: resolves({
      customDbPath: null,
      files: [],
      customDbInDataDir: false,
      fallbackDbPath: null,
      previousDbPath: null,
      dataDirBackups: [],
    }),
    export_database: resolves('C:/test/export.sqlite'),
    import_database: resolves(null),
    restore_backup: resolves(null),
    change_db_path: resolves(null),
    apply_db_path_change: resolves(null),
    reset_db_path: resolves(null),
    factory_reset: resolves({ notDeleted: [] }),
    restart_app: resolves(null),
  });
});

describe('Datenbank-Aktionen warten auf ausstehende Löschungen', () => {
  it.each(ACTIONS)('$name: delete_event läuft zuerst und wird abgewartet', async (action) => {
    const trigger = await action.open();
    await scheduleDelete();
    const del = hang('delete_event');

    fireEvent.click(trigger);
    await settle();
    expect(count('delete_event')).toBe(1);
    expect(count(action.cmd)).toBe(0);

    await del.resolve();
    await waitFor(() => expect(count(action.cmd)).toBe(1));
    expect(calls.indexOf('delete_event')).toBeLessThan(calls.indexOf(action.cmd));
  });

  it.each(ACTIONS)('$name: scheitert die Löschung, läuft nichts', async (action) => {
    const trigger = await action.open();
    await scheduleDelete();
    handlers.delete_event = rejects('Termin wurde bereits eingeladen');

    fireEvent.click(trigger);

    await waitFor(() => expect(errorToasts()).toContain(PENDING_DELETE_ABORTED));
    await settle();
    expect(count(action.cmd)).toBe(0);
    expect(isEventHidden(mockEvent)).toBe(false);
  });

  it.each(ACTIONS)('$name: ohne ausstehende Löschung wie bisher', async (action) => {
    const trigger = await action.open();
    await settle();
    calls.length = 0;

    fireEvent.click(trigger);
    await settle();

    expect(calls).toEqual(action.ipc);
  });

  it('Werksreset: nach dem Abbruch bleibt der Dialog bedienbar', async () => {
    localStorage.setItem('bandcal:probe', 'x');
    const trigger = await byName('Werksreset').open();
    await scheduleDelete();
    handlers.delete_event = rejects('Termin wurde bereits eingeladen');

    fireEvent.click(trigger);

    await waitFor(() => expect(errorToasts()).toContain(PENDING_DELETE_ABORTED));
    await settle();
    expect(screen.queryByRole('button', { name: 'Neu starten' })).not.toBeInTheDocument();
    expect(button('App zurücksetzen')).toBeEnabled();
    expect(inDialog('Abbrechen')).toBeEnabled();
    expect(localStorage.getItem('bandcal:probe')).toBe('x');
    expect(count('restart_app')).toBe(0);
  });

  it.each(['Speicherortwechsel', 'Übernehmen', 'Überschreiben'])(
    '%s: nach dem Abbruch sind beide Marker weg',
    async (name) => {
      const trigger = await byName(name).open();
      await scheduleDelete();
      handlers.delete_event = rejects('Termin wurde bereits eingeladen');

      fireEvent.click(trigger);

      await waitFor(() => expect(errorToasts()).toContain(PENDING_DELETE_ABORTED));
      expect(localStorage.getItem(CHANGED_KEY)).toBeNull();
      expect(localStorage.getItem(ADOPTED_KEY)).toBeNull();
    },
  );
});

// Während eine Aktion wartet oder läuft, startet keine zweite. Ein Doppelklick
// darf auch nicht als „zweiter Versuch“ nach einer Ablehnung gelten.
describe('Sperre vom ersten Klick bis zum Ende der Aktion', () => {
  it.each(ACTIONS)('$name: Doppelklick löst genau einen Aufruf aus', async (action) => {
    const trigger = await action.open();
    await scheduleDelete();
    const del = hang('delete_event');

    fireEvent.click(trigger);
    fireEvent.click(trigger);
    await del.resolve();
    await settle();

    expect(count(action.cmd)).toBe(1);
  });

  it.each(ACTIONS)('$name: Doppelklick bei nicht prüfbarem Merker läuft nie', async (action) => {
    const trigger = await action.open();
    await settle();
    calls.length = 0;
    const list = seedUnreadableMarker();

    fireEvent.click(trigger);
    fireEvent.click(trigger);
    await list.reject('Datenbank beschädigt');
    await settle();

    expect(count(action.cmd)).toBe(0);
  });

  it('Export läuft: Import und Wiederherstellen sind gesperrt', async () => {
    await renderBackup();
    const list = seedUnreadableMarker();

    fireEvent.click(button('Sicherung erstellen'));
    expect(button('Wiederherstellen')).toBeDisabled();
    expect(button(/Sicherung vom .* wiederherstellen/)).toBeDisabled();
    await list.reject('Datenbank beschädigt');
    await settle();

    expect(button('Wiederherstellen')).toBeEnabled();
    expect(button(/Sicherung vom .* wiederherstellen/)).toBeEnabled();
  });

  it.each(['Import', 'Wiederherstellen'])(
    '%s läuft: Export und beide Wiederherstellen-Knöpfe sind gesperrt',
    async (name) => {
      const action = byName(name);
      const trigger = await action.open();
      hang(action.cmd);

      fireEvent.click(trigger);
      await settle();

      expect(button('Sicherung erstellen')).toBeDisabled();
      expect(button('Wiederherstellen')).toBeDisabled();
      expect(button(/Sicherung vom .* wiederherstellen/)).toBeDisabled();
    },
  );

  it.each(['Speicherortwechsel', 'Übernehmen', 'Überschreiben', 'Pfad-Reset'])(
    '%s läuft: Ändern und Zurücksetzen sind gesperrt',
    async (name) => {
      handlers.get_db_path = resolves({ path: DB_PATH, isNetwork: false, isCustom: true });
      const action = byName(name);
      const trigger = await action.open();
      hang(action.cmd);

      fireEvent.click(trigger);
      await settle();

      expect(button('Speicherort ändern')).toBeDisabled();
      expect(button('Auf Standard zurücksetzen')).toBeDisabled();
    },
  );
});

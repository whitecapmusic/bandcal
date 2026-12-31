import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { useEffect, useRef } from 'react';
import { render, screen, act, fireEvent, waitFor } from '@testing-library/react';
import { createMemoryRouter, RouterProvider } from 'react-router';
import { Dialog } from 'radix-ui';
import AppShell from '@/components/layout/AppShell';
import { SHORTCUTS } from '@/components/layout/ShortcutsDialog';
import { clearJumpTarget, useJumpTarget, type JumpTarget } from '@/lib/jumpTarget';
import {
  resetPendingDeletesForTests,
  scheduleEventDelete,
  undoEventDelete,
} from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import type { BandEvent, Blocker, Member } from '@/lib/api';

// Seam-Test UX-12: echte AppShell, echte Suche und echter Router.
vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    custom: vi.fn(),
    dismiss: vi.fn(),
  }),
}));
vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => <div data-sonner-toaster /> }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({ triggerFullSync: vi.fn(), isSyncing: false }),
}));
vi.mock('@/components/icloud/IcloudTransferDialog', () => ({ IcloudTransferDialog: () => null }));

const mockListEvents = vi.fn();
const mockListBlockers = vi.fn();
const mockListMembers = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => Promise.reject(new Error('nicht verfügbar')),
      getStartupStatus: () => Promise.reject(new Error('nicht verfügbar')),
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
      deleteEvent: () => Promise.resolve(),
      listEvents: () => mockListEvents() as Promise<BandEvent[]>,
      listBlockers: (...args: unknown[]) => mockListBlockers(...args) as Promise<Blocker[]>,
      listMembers: () => mockListMembers() as Promise<Member[]>,
    },
  };
});

function event(id: number, title: string, day: string): BandEvent {
  return {
    id,
    uid: `uid-${id}`,
    title,
    start_at: `${day}T20:00:00.000Z`,
    end_at: `${day}T23:00:00.000Z`,
    location: null,
    description: null,
    manager_notes: null,
    all_day: 0,
    event_type: 'Gig',
    status: 'TENTATIVE',
    sequence: 0,
    created_at: '2027-01-01T00:00:00.000Z',
    updated_at: '2027-01-01T00:00:00.000Z',
  };
}

const sommerfest = event(1, 'Sommerfest', '2099-07-01');
const herbstfest = event(2, 'Herbstfest', '2099-10-01');
const winterfest = event(3, 'Winterfest', '2000-01-01');

const urlaub: Blocker = {
  id: 7,
  member_id: 1,
  start_at: '2099-08-01T00:00:00.000Z',
  end_at: '2099-08-01T23:59:59.000Z',
  title: 'Urlaubsfest',
  note: null,
  manager_notes: null,
  all_day: 1,
  feed_uid: null,
  source: 'manual',
  recurrence_group_id: null,
  created_at: '2027-01-01T00:00:00.000Z',
  deletable: 1,
};

const anna: Member = {
  id: 1,
  name: 'Anna',
  email: 'anna@example.com',
  role: 'Musiker',
  instrument: null,
  tags: null,
  active: 1,
  created_at: '2027-01-01T00:00:00.000Z',
  updated_at: '2027-01-01T00:00:00.000Z',
};

/** Jeder Sprung, wie ihn eine Zielseite sieht. */
let jumps: (JumpTarget & { searchInDom: boolean })[] = [];

/** Steht für die Zielseiten aus 15-28 und 15-29: nimmt beim Sprung den Fokus. */
function JumpProbe({ kind }: { kind: JumpTarget['kind'] }) {
  const target = useJumpTarget(kind);
  const row = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!target) return;
    jumps.push({ ...target, searchInDom: document.querySelector('[role="dialog"]') !== null });
    row.current?.focus();
  }, [target]);
  return (
    <button ref={row} type="button">
      Zielzeile {kind}
    </button>
  );
}

function Page({ kind }: { kind?: JumpTarget['kind'] }) {
  return (
    <div>
      <input aria-label="Seitenfeld" />
      <div role="presentation" onKeyDown={(e) => e.stopPropagation()}>
        <button type="button">Schluckt Tasten</button>
      </div>
      {kind && <JumpProbe kind={kind} />}
    </div>
  );
}

function DialogPage() {
  return (
    <Dialog.Root defaultOpen>
      <Dialog.Portal>
        <Dialog.Content aria-describedby={undefined}>
          <Dialog.Title>Fremder Dialog</Dialog.Title>
          <input aria-label="Dialogfeld" />
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function renderShell(path = '/') {
  const router = createMemoryRouter(
    [
      {
        path: '/',
        element: <AppShell />,
        children: [
          { index: true, element: <Page /> },
          { path: 'events', element: <Page kind="event" /> },
          { path: 'blockers', element: <Page kind="blocker" /> },
          { path: 'dialog', element: <DialogPage /> },
        ],
      },
    ],
    { initialEntries: [path] },
  );
  render(<RouterProvider router={router} />);
  return router;
}

function press(key: string, init: KeyboardEventInit = {}, target?: Element): KeyboardEvent {
  const ev = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  act(() => {
    (target ?? document.activeElement ?? document.body).dispatchEvent(ev);
  });
  return ev;
}

const searchDialog = () =>
  screen.queryByRole('dialog', { name: 'Termine und Sperrtermine suchen' });
const searchField = () => screen.getByRole('combobox');
const options = () => screen.queryAllByRole('option');
const selected = () => options().find((o) => o.getAttribute('aria-selected') === 'true');
const type = (value: string) => fireEvent.change(searchField(), { target: { value } });

/** Sucht und wartet, bis die Daten geladen sind. */
async function openAndSearch(query: string) {
  press('f', { ctrlKey: true });
  await waitFor(() => expect(screen.queryByText('Wird geladen')).toBeNull());
  type(query);
}

/** Lässt die Fokus-Rückgabe von Radix (setTimeout 0) durchlaufen. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 20)));

beforeEach(() => {
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  jumps = [];
  mockListEvents.mockReset().mockResolvedValue([winterfest, herbstfest, sommerfest]);
  mockListBlockers.mockReset().mockResolvedValue([urlaub]);
  mockListMembers.mockReset().mockResolvedValue([anna]);
});

afterEach(() => {
  act(() => {
    resetPendingDeletesForTests();
    clearJumpTarget();
  });
});

describe('Strg+F', () => {
  it('öffnet die Suche auch aus einem Eingabefeld und setzt den Fokus ins Suchfeld', async () => {
    renderShell();
    const field = await screen.findByLabelText('Seitenfeld');
    field.focus();
    const ev = press('f', { ctrlKey: true });
    expect(ev.defaultPrevented).toBe(true);
    expect(searchDialog()).not.toBeNull();
    await waitFor(() => expect(searchField()).toHaveFocus());
  });

  it('wirkt auch, wenn ein Element die Taste nicht weitergibt', async () => {
    renderShell();
    const button = await screen.findByText('Schluckt Tasten');
    button.focus();
    expect(press('f', { ctrlKey: true }).defaultPrevented).toBe(true);
    expect(searchDialog()).not.toBeNull();
  });

  it('unterdrückt F3 und Strg+G, ohne zu suchen', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    expect(press('F3').defaultPrevented).toBe(true);
    expect(press('g', { ctrlKey: true }).defaultPrevented).toBe(true);
    expect(searchDialog()).toBeNull();
  });

  it('lässt AltGr+F unberührt', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    expect(press('f', { ctrlKey: true, altKey: true }).defaultPrevented).toBe(false);
    expect(searchDialog()).toBeNull();
  });

  it('öffnet bei offenem Dialog nichts und lässt ihn stehen', async () => {
    renderShell('/dialog');
    await screen.findByText('Fremder Dialog');
    expect(press('f', { ctrlKey: true }).defaultPrevented).toBe(true);
    expect(searchDialog()).toBeNull();
    expect(screen.getByText('Fremder Dialog')).toBeInTheDocument();
  });

  it('öffnet keine zweite Suche', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('fest');
    expect(press('f', { ctrlKey: true }).defaultPrevented).toBe(true);
    expect(screen.getAllByRole('dialog')).toHaveLength(1);
    expect(searchField()).toHaveValue('fest');
  });

  it('steht in der Übersicht der Tastenkürzel', () => {
    expect(SHORTCUTS).toContainEqual({ keys: 'Strg+F', label: 'Suchen' });
  });
});

describe('Suchfenster', () => {
  it('lädt bei jedem Öffnen frisch, Sperrtermine samt vergangenen', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('fest');
    expect(mockListBlockers).toHaveBeenLastCalledWith(undefined, true);
    press('Escape');
    await settle();
    mockListEvents.mockResolvedValue([event(9, 'Neues Fest', '2099-01-01')]);
    await openAndSearch('neues');
    expect(options()).toHaveLength(1);
    expect(mockListEvents).toHaveBeenCalledTimes(2);
    expect(mockListMembers).toHaveBeenCalledTimes(2);
  });

  it('zeigt „Wird geladen“, solange die Daten fehlen', async () => {
    mockListEvents.mockReturnValue(new Promise(() => {}));
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    press('f', { ctrlKey: true });
    expect(screen.getByText('Wird geladen')).toBeInTheDocument();
    type('fest');
    expect(screen.queryByText(/Nichts gefunden/)).toBeNull();
  });

  it('bietet nach einem Ladefehler „Erneut versuchen“ an', async () => {
    mockListEvents.mockRejectedValueOnce('Datenbank gesperrt');
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    press('f', { ctrlKey: true });
    fireEvent.click(await screen.findByRole('button', { name: 'Erneut versuchen' }));
    expect(searchField()).toHaveFocus();
    await waitFor(() => expect(screen.queryByText('Wird geladen')).toBeNull());
    type('sommer');
    expect(options()).toHaveLength(1);
  });

  it('nennt Titel, Datum, Art und „vergangen“ als Text', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('fest');
    expect(options().map((o) => o.textContent)).toEqual([
      'Sommerfest01.07.2099 · Termin',
      'Urlaubsfest01.08.2099 · Sperrtermin · Anna',
      'Herbstfest01.10.2099 · Termin',
      'Winterfest01.01.2000 · Termin · vergangen',
    ]);
    expect(screen.getByText('4 Treffer')).toHaveAttribute('aria-live', 'polite');
  });

  it('wandert mit den Pfeiltasten durch die Treffer, der Fokus bleibt im Feld', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('fest');
    const field = searchField();
    expect(field).toHaveAttribute('aria-controls', screen.getByRole('listbox').id);
    expect(selected()).toHaveTextContent('Sommerfest');
    expect(field).toHaveAttribute('aria-activedescendant', selected()?.id);

    press('ArrowUp');
    expect(selected()).toHaveTextContent('Sommerfest');
    press('ArrowDown');
    press('ArrowDown');
    expect(selected()).toHaveTextContent('Herbstfest');
    expect(field).toHaveAttribute('aria-activedescendant', selected()?.id);
    press('ArrowUp');
    expect(selected()).toHaveTextContent('Urlaubsfest');
    for (let i = 0; i < 9; i++) press('ArrowDown');
    expect(selected()).toHaveTextContent('Winterfest');
    expect(field).toHaveFocus();

    type('erfest');
    expect(selected()).toHaveTextContent('Sommerfest');
  });

  it('scrollt den markierten Treffer in den sichtbaren Bereich', async () => {
    const scrolled: string[] = [];
    Element.prototype.scrollIntoView = function (this: Element) {
      scrolled.push(this.textContent ?? '');
    };
    try {
      renderShell();
      await screen.findByLabelText('Seitenfeld');
      await openAndSearch('fest');
      press('ArrowDown');
      expect(scrolled[scrolled.length - 1]).toContain('Urlaubsfest');
    } finally {
      delete (Element.prototype as Partial<Element>).scrollIntoView;
    }
  });

  it('meldet keinen Treffer und kürzt lange Listen', async () => {
    mockListEvents.mockResolvedValue(
      Array.from({ length: 73 }, (_, i) => event(i + 1, `Probe ${i + 1}`, '2099-01-01')),
    );
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('zzz');
    expect(screen.getByText('Nichts gefunden für „zzz“')).toBeInTheDocument();
    type('probe');
    expect(options()).toHaveLength(50);
    expect(
      screen.getByText('50 von 73 Treffern, gib mehr ein, um einzugrenzen'),
    ).toBeInTheDocument();
  });

  it('gibt nach Esc den Fokus zurück', async () => {
    renderShell();
    const field = await screen.findByLabelText('Seitenfeld');
    field.focus();
    await openAndSearch('fest');
    press('Escape');
    await waitFor(() => expect(searchDialog()).toBeNull());
    await waitFor(() => expect(field).toHaveFocus());
    expect(jumps).toEqual([]);
  });

  it('bleibt beim Klick auf eine Meldung offen', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('fest');
    await settle();
    fireEvent.pointerDown(document.querySelector('[data-sonner-toaster]')!);
    await settle();
    expect(searchDialog()).not.toBeNull();
  });

  it('lässt ausgeblendete Termine weg und zeigt sie nach „Rückgängig“ wieder', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await act(async () => {
      expect(await scheduleEventDelete(sommerfest)).toBe(true);
    });
    await openAndSearch('sommer');
    expect(options()).toHaveLength(0);
    act(() => {
      expect(undoEventDelete(sommerfest.id)).toBe(true);
    });
    expect(options()).toHaveLength(1);
  });
});

describe('Treffer öffnen', () => {
  it('führt mit Enter vom Dashboard zum Termin', async () => {
    const router = renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('herbst');
    press('Enter');
    await waitFor(() => expect(jumps).toEqual([{ kind: 'event', id: 2, searchInDom: false }]));
    expect(router.state.location.pathname).toBe('/events');
    await settle();
    expect(screen.getByText('Zielzeile event')).toHaveFocus();
  });

  it('führt per Maus zum Sperrtermin', async () => {
    const router = renderShell('/events');
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('urlaub');
    fireEvent.click(options()[0]);
    await waitFor(() => expect(jumps).toEqual([{ kind: 'blocker', id: 7, searchInDom: false }]));
    expect(router.state.location.pathname).toBe('/blockers');
    await settle();
    expect(screen.getByText('Zielzeile blocker')).toHaveFocus();
  });

  it('springt auf der offenen Seite, auch zweimal, ohne Fokus zurück zum Öffner', async () => {
    const router = renderShell('/events');
    const field = await screen.findByLabelText('Seitenfeld');
    for (const times of [1, 2]) {
      field.focus();
      await openAndSearch('sommer');
      press('Enter');
      await waitFor(() => expect(jumps).toHaveLength(times));
      await settle();
      expect(screen.getByText('Zielzeile event')).toHaveFocus();
    }
    expect(jumps.map((j) => [j.id, j.searchInDom])).toEqual([
      [1, false],
      [1, false],
    ]);
    expect(router.state.location.pathname).toBe('/events');
  });
});

/**
 * Stellt die Schließ-Animation nach: Radix-Presence hält den Inhalt gemountet,
 * solange sich `animationName` mit `data-state` ändert und kein `animationend` kommt.
 */
function animateExit() {
  let running = true;
  const real = window.getComputedStyle.bind(window);
  const spy = vi.spyOn(window, 'getComputedStyle').mockImplementation((element, pseudo) => {
    return new Proxy(real(element, pseudo), {
      get(style, property) {
        if (property === 'animationName') {
          if (!running) return 'none';
          return element.getAttribute('data-state') === 'closed' ? 'exit' : 'enter';
        }
        const value: unknown = Reflect.get(style, property);
        return typeof value === 'function' ? (value.bind(style) as unknown) : value;
      },
    });
  });
  return {
    /** Ab jetzt hängt ein Schließen den Inhalt sofort aus. */
    stop: () => {
      running = false;
    },
    restore: () => spy.mockRestore(),
  };
}

describe('Wiederöffnen während der Schließ-Animation', () => {
  let exit: ReturnType<typeof animateExit>;
  beforeEach(() => {
    exit = animateExit();
  });
  afterEach(() => exit.restore());

  /** Wartet nach dem Schließen und belegt: zu, aber noch gemountet. */
  async function expectClosing(dialog: HTMLElement) {
    await settle();
    expect(dialog).toBeInTheDocument();
    expect(dialog).toHaveAttribute('data-state', 'closed');
  }

  function reopen(dialog: HTMLElement) {
    press('f', { ctrlKey: true });
    expect(searchDialog()).toBe(dialog);
    expect(dialog).toHaveAttribute('data-state', 'open');
  }

  it('verwirft den gewählten Treffer: Das nächste Esc springt nicht', async () => {
    const router = renderShell();
    const field = await screen.findByLabelText('Seitenfeld');
    field.focus();
    await openAndSearch('sommer');
    const dialog = searchDialog()!;
    press('Enter');
    await expectClosing(dialog);
    reopen(dialog);
    exit.stop();
    press('Escape');
    await waitFor(() => expect(searchDialog()).toBeNull());
    await settle();
    expect(jumps).toEqual([]);
    expect(router.state.location.pathname).toBe('/');
    expect(field).toHaveFocus();
  });

  it('beginnt mit leerer Eingabe, neuen Daten und dem Fokus im Feld', async () => {
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    await openAndSearch('fest');
    const dialog = searchDialog()!;
    const close = screen.getByRole('button', { name: 'Schließen' });
    close.focus();
    fireEvent.click(close);
    await expectClosing(dialog);
    mockListEvents.mockResolvedValue([event(9, 'Neues Fest', '2099-01-01')]);
    reopen(dialog);
    expect(searchField()).toHaveValue('');
    expect(searchField()).toHaveFocus();
    await waitFor(() => expect(screen.queryByText('Wird geladen')).toBeNull());
    type('neues');
    expect(options()).toHaveLength(1);
  });

  it('verwirft eine Ladung aus dem vorigen Öffnen', async () => {
    let finishOld: (events: BandEvent[]) => void = () => {};
    mockListEvents.mockReturnValueOnce(
      new Promise<BandEvent[]>((resolve) => {
        finishOld = resolve;
      }),
    );
    renderShell();
    await screen.findByLabelText('Seitenfeld');
    press('f', { ctrlKey: true });
    const dialog = searchDialog()!;
    press('Escape');
    await expectClosing(dialog);
    reopen(dialog);
    await waitFor(() => expect(screen.queryByText('Wird geladen')).toBeNull());
    await act(async () => {
      finishOld([event(9, 'Veraltetes Fest', '2099-01-01')]);
      await Promise.resolve();
    });
    await settle();
    type('fest');
    expect(screen.queryByText('Veraltetes Fest')).toBeNull();
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();
  });
});

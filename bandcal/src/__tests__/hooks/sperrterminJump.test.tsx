import { StrictMode } from 'react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { createMemoryRouter, RouterProvider } from 'react-router';
import { format } from 'date-fns';
import { de } from 'date-fns/locale';
import { toast } from 'sonner';
import AppShell from '@/components/layout/AppShell';
import Sperrtermine from '@/routes/Sperrtermine';
import { clearJumpTarget, setJumpTarget, useJumpTarget, type JumpTarget } from '@/lib/jumpTarget';
import { resetPendingDeletesForTests } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { mockSettings } from '@/__tests__/fixtures/fixtures';
import { settleFrames } from '@/test/settleFrames';
import type { Blocker, Member } from '@/lib/api';

// UX-12, D-26: Ein Suchtreffer führt zur Zeile des Sperrtermins. Naht: echte AppShell,
// echtes Suchfenster, echte Sperrtermine-Seite.

/** Was das Backend als „jetzt“ für „Vergangene aus“ nimmt. */
const NOW = '2026-06-15T12:00:00.000Z';

const backend = vi.hoisted(() => ({
  blockers: [] as Blocker[],
  /** Gesetzt: listBlockers antwortet erst, wenn das Versprechen erfüllt ist. */
  gate: null as Promise<void> | null,
  /** Solange true, scheitert listBlockers. */
  fail: false,
}));

const mocks = vi.hoisted(() => ({
  listBlockers: vi.fn(),
  listMembers: vi.fn(),
  listEvents: vi.fn(),
  getSettings: vi.fn(),
}));

vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({ isSyncing: false, caldavSyncError: null, triggerFullSync: vi.fn() }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('sonner', () => ({
  toast: Object.assign(vi.fn(), {
    dismiss: vi.fn(),
    success: vi.fn(),
    warning: vi.fn(),
    error: vi.fn(),
    info: vi.fn(),
    custom: vi.fn(),
  }),
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      ...mocks,
      getStartupStatus: () => Promise.reject(new Error('nicht verfügbar')),
      getDbPath: () =>
        Promise.resolve({ path: 'C:/test/bandcal.sqlite', isNetwork: false, isCustom: false }),
    },
  };
});

const member = (id: number, name: string): Member => ({
  id,
  name,
  email: `${name.toLowerCase()}@test.local`,
  role: 'Musiker',
  instrument: null,
  tags: '[]',
  active: 1,
  created_at: '2026-01-01T00:00:00.000Z',
  updated_at: '2026-01-01T00:00:00.000Z',
});

function blocker(id: number, memberId: number, day: string, title: string): Blocker {
  return {
    id,
    member_id: memberId,
    start_at: `${day}T00:00:00.000Z`,
    end_at: `${day}T23:59:59.000Z`,
    title,
    note: null,
    manager_notes: null,
    all_day: 1,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2026-01-01T00:00:00.000Z',
    deletable: 1,
  };
}

const ZAHNARZT = blocker(1, 1, '2099-06-20', 'Zahnarzt');
const URLAUB = blocker(2, 2, '2099-07-22', 'Urlaub');
const MESSE = blocker(3, 2, '2001-03-05', 'Messe');
const NEU = blocker(4, 1, '2099-08-03', 'Klassenfahrt');
const KAPUTT: Blocker = { ...blocker(5, 1, '2099-06-01', 'Kaputt'), start_at: 'kaputt' };
const NOT_FOUND = 'Der Sperrtermin wurde nicht gefunden.';
const LOAD_FAILED = 'Sperrtermine konnten nicht geladen werden.';

const scrolled = vi.fn();

const monthName = (date: Date) => `Sperrkalender ${format(date, 'MMMM yyyy', { locale: de })}`;
const calendar = () => screen.queryByRole('grid', { name: /^Sperrkalender/ });
const shownMonth = () => calendar()?.getAttribute('aria-label');
/** Der Knopf der Listenzeile. Balken und Suchtreffer haben kein `aria-expanded`. */
// Ohne Rollensuche: Über den ganzen Kalender ist sie in `waitFor` unter Last zu langsam.
const rowButton = (title: string) =>
  Array.from(document.querySelectorAll<HTMLButtonElement>('button[aria-expanded]')).find((el) =>
    el.textContent?.includes(title),
  );
const button = (name: string) => screen.getByRole('button', { name });
const memberSelect = () => screen.getByRole<HTMLSelectElement>('combobox', { name: /Mitglied/ });
const filterMember = (id: number | '') =>
  fireEvent.change(memberSelect(), { target: { value: String(id) } });
const jump = (id: number) => act(() => setJumpTarget({ kind: 'blocker', id }));
/** Ein Ladevorgang der Seite holt die Mitglieder genau einmal. */
const loads = () => mocks.listMembers.mock.calls.length;

/**
 * Liest das offene Sprungziel. Die Sonde wird nur einmal gerendert: `renderHook` in
 * `waitFor` ändert das DOM und ruft die Prüfung damit endlos selbst auf.
 */
let targetProbe: { current: JumpTarget | null };
const pendingTarget = () => targetProbe.current;

/** Lässt `listBlockers` warten, bis die zurückgegebene Funktion gerufen wird. */
function hold(): () => Promise<void> {
  let open = () => {};
  backend.gate = new Promise<void>((resolve) => {
    open = resolve;
  });
  return async () => {
    backend.gate = null;
    open();
    await settleFrames();
  };
}

/** Zeile aufgeklappt, fokussiert und gescrollt, richtiger Monat, Sprungziel verbraucht. */
async function expectJumpedTo(target: Blocker) {
  // Ein Filterwechsel lädt erst neu, dann kommt der Sprung.
  await settleFrames();
  await waitFor(() => expect(rowButton(target.title)).toHaveFocus());
  await waitFor(() => expect(rowButton(target.title)).toHaveAttribute('aria-expanded', 'true'));
  const row = rowButton(target.title)!.parentElement;
  expect(scrolled).toHaveBeenCalledWith(row, { block: 'center' }, expect.any(String));
  // Zuletzt mit aufgeklappten Details, sonst lägen sie bei der letzten Zeile unter dem Rand.
  expect(scrolled).toHaveBeenLastCalledWith(row, { block: 'nearest' }, 'true');
  expect(shownMonth()).toBe(monthName(new Date(target.start_at.slice(0, -1))));
  expect(pendingTarget()).toBeNull();
}

function renderShell(path = '/blockers', { strict = false } = {}) {
  const router = createMemoryRouter(
    [
      {
        path: '/',
        element: <AppShell />,
        children: [
          { index: true, element: <p>Dashboard-Platzhalter</p> },
          { path: 'blockers', element: <Sperrtermine /> },
        ],
      },
    ],
    { initialEntries: [path] },
  );
  const app = <RouterProvider router={router} />;
  render(strict ? <StrictMode>{app}</StrictMode> : app);
  return router;
}

/** Seite ist geladen, die erste Zeile steht da. */
async function renderLoaded() {
  const router = renderShell();
  await waitFor(() => expect(rowButton(ZAHNARZT.title)).toBeDefined());
  await settleFrames();
  return router;
}

async function search(title: string) {
  act(() => {
    document.body.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true }),
    );
  });
  await waitFor(() => expect(screen.queryByText('Wird geladen')).toBeNull());
  const field = screen.getByRole('combobox');
  fireEvent.change(field, { target: { value: title } });
  await screen.findByRole('option');
  fireEvent.keyDown(field, { key: 'Enter' });
}

beforeEach(() => {
  // react-resizable-panels und Radix brauchen ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  vi.clearAllMocks();
  targetProbe = renderHook(() => useJumpTarget('blocker')).result;
  // jsdom kennt scrollIntoView nicht.
  Element.prototype.scrollIntoView = function (this: Element, arg?: unknown) {
    if (this.getAttribute('role') === 'option') return;
    scrolled(this, arg, this.querySelector('button')?.getAttribute('aria-expanded'));
  };
  resetPendingDeletesForTests();
  resetSyncActivityForTests({ idle: true });
  backend.blockers = [ZAHNARZT, URLAUB, MESSE];
  backend.gate = null;
  backend.fail = false;
  mocks.getSettings.mockResolvedValue(mockSettings);
  // Jeder Aufruf liefert ein neues Array, wie das Backend.
  mocks.listBlockers.mockImplementation((memberId?: number, includePast?: boolean) => {
    const answer = () => {
      // So kommt ein Fehler aus invoke an: als Text.
      // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors
      if (backend.fail) return Promise.reject('Datenbank gesperrt');
      return Promise.resolve(
        backend.blockers.filter(
          (b) =>
            (memberId === undefined || b.member_id === memberId) &&
            (includePast || b.end_at >= NOW),
        ),
      );
    };
    return backend.gate ? backend.gate.then(answer) : answer();
  });
  mocks.listMembers.mockImplementation(() =>
    Promise.resolve([member(1, 'Anna'), member(2, 'Ben')]),
  );
  mocks.listEvents.mockImplementation(() => Promise.resolve([]));
});

afterEach(() => {
  act(() => {
    resetPendingDeletesForTests();
    clearJumpTarget();
  });
  delete (Element.prototype as Partial<Element>).scrollIntoView;
});

describe('Sprung zum Sperrtermin', () => {
  it.each([false, true])(
    'vor dem Öffnen gesetzt (StrictMode: %s): Monat, Zeile aufgeklappt und fokussiert',
    async (strict) => {
      jump(URLAUB.id);
      renderShell('/blockers', { strict });
      await expectJumpedTo(URLAUB);
      expect(screen.queryByRole('dialog')).toBeNull();
    },
  );

  it('bei offener Seite, ohne neu zu laden', async () => {
    await renderLoaded();
    const before = loads();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    expect(loads()).toBe(before);
    // Künftige Sperre ohne störenden Filter: „Vergangene“ bleibt aus.
    expect(button('Vergangene ein')).toBeInTheDocument();
  });

  it.each(['/', '/blockers'])('Naht: Strg+F von %s aus', async (path) => {
    const router = renderShell(path);
    if (path === '/') await screen.findByText('Dashboard-Platzhalter');
    else await waitFor(() => expect(rowButton(URLAUB.title)).toBeDefined());
    await search('Urlaub');
    await waitFor(() => expect(router.state.location.pathname).toBe('/blockers'));
    await expectJumpedTo(URLAUB);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('vergangene Sperre: schaltet „Vergangene“ ein', async () => {
    await renderLoaded();
    jump(MESSE.id);
    await expectJumpedTo(MESSE);
    expect(button('Vergangene aus')).toBeInTheDocument();
  });

  it('Mitgliedsfilter auf anderem Mitglied: wird zurückgesetzt', async () => {
    await renderLoaded();
    filterMember(1);
    await settleFrames();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    expect(memberSelect().value).toBe('');
    expect(button('Vergangene ein')).toBeInTheDocument();
  });

  it('passender Mitgliedsfilter bleibt', async () => {
    await renderLoaded();
    filterMember(2);
    await settleFrames();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    expect(memberSelect().value).toBe('2');
  });

  it('anderes Mitglied und vergangen: beides wird umgestellt', async () => {
    await renderLoaded();
    filterMember(1);
    await settleFrames();
    jump(MESSE.id);
    await expectJumpedTo(MESSE);
    expect(memberSelect().value).toBe('');
    expect(button('Vergangene aus')).toBeInTheDocument();
  });

  it('Matrix: wechselt zur Kalenderansicht', async () => {
    await renderLoaded();
    fireEvent.click(button('Matrix'));
    expect(calendar()).toBeNull();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
  });

  it('derselbe Treffer zweimal springt zweimal, auch in eine zugeklappte Zeile', async () => {
    await renderLoaded();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    fireEvent.click(rowButton(URLAUB.title)!);
    expect(rowButton(URLAUB.title)).toHaveAttribute('aria-expanded', 'false');
    act(() => rowButton(URLAUB.title)!.blur());
    scrolled.mockClear();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
  });

  it('eine später neu eingehängte Zeile klappt nicht von selbst wieder auf', async () => {
    await renderLoaded();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    filterMember(1);
    await settleFrames();
    expect(rowButton(URLAUB.title)).toBeUndefined();
    filterMember('');
    await settleFrames();
    expect(rowButton(URLAUB.title)).toHaveAttribute('aria-expanded', 'false');
  });

  it('eine noch gehaltene Enter-Taste klappt die Zeile nicht wieder zu', async () => {
    await renderLoaded();
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    // fireEvent meldet false, wenn die Voreinstellung (hier: der Klick) verhindert wurde.
    expect(fireEvent.keyDown(rowButton(URLAUB.title)!, { key: 'Enter', repeat: true })).toBe(false);
    expect(fireEvent.keyDown(rowButton(URLAUB.title)!, { key: 'Enter' })).toBe(true);
  });

  it('in der Legende ausgeblendetes Mitglied bleibt ausgeblendet, die Zeile steht trotzdem', async () => {
    await renderLoaded();
    fireEvent.click(button('Ben'));
    expect(button('Ben')).toHaveAttribute('aria-pressed', 'false');
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    expect(button('Ben')).toHaveAttribute('aria-pressed', 'false');
  });
});

describe('Sperre fehlt im gezeigten Stand', () => {
  it('lädt genau einmal neu und springt', async () => {
    await renderLoaded();
    const before = loads();
    backend.blockers = [...backend.blockers, NEU];
    jump(NEU.id);
    await expectJumpedTo(NEU);
    expect(loads()).toBe(before + 1);
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('gibt es nicht: Meldung nach genau einem Neuladen, Ansicht unverändert', async () => {
    await renderLoaded();
    fireEvent.click(button('Matrix'));
    const before = loads();
    jump(99);
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith(NOT_FOUND));
    await settleFrames();
    expect(toast.error).toHaveBeenCalledTimes(1);
    expect(loads()).toBe(before + 1);
    expect(pendingTarget()).toBeNull();
    expect(calendar()).toBeNull();
    fireEvent.click(button('Kalender'));
    expect(shownMonth()).toBe(monthName(new Date()));
    expect(memberSelect().value).toBe('');
    expect(button('Vergangene ein')).toBeInTheDocument();
  });

  it('Zeile lässt sich nicht anzeigen (kaputtes Datum): dieselbe Meldung, Ziel gelöscht', async () => {
    backend.blockers = [ZAHNARZT, KAPUTT];
    await renderLoaded();
    jump(KAPUTT.id);
    await waitFor(() => expect(toast.error).toHaveBeenCalledWith(NOT_FOUND));
    expect(pendingTarget()).toBeNull();
    expect(shownMonth()).toBe(monthName(new Date()));
  });

  it('ein anderes Laden überholt das Nachladen: springt trotzdem', async () => {
    await renderLoaded();
    backend.blockers = [...backend.blockers, NEU];
    const release = hold();
    jump(NEU.id);
    fireEvent.click(button('Vergangene ein'));
    await release();
    await expectJumpedTo(NEU);
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('ein anderes Laden überholt das Nachladen, die Sperre fehlt auch dort: Meldung', async () => {
    await renderLoaded();
    const release = hold();
    jump(99);
    fireEvent.click(button('Vergangene ein'));
    await release();
    expect(toast.error).toHaveBeenCalledWith(NOT_FOUND);
    expect(pendingTarget()).toBeNull();
  });
});

describe('Laden scheitert', () => {
  it('erstes Laden: Ziel gelöscht, kein Sprung nach „Erneut versuchen“', async () => {
    backend.fail = true;
    jump(URLAUB.id);
    renderShell();
    await screen.findByText(LOAD_FAILED);
    await settleFrames();
    expect(pendingTarget()).toBeNull();
    backend.fail = false;
    fireEvent.click(button('Erneut versuchen'));
    await waitFor(() => expect(rowButton(URLAUB.title)).toBeDefined());
    await settleFrames();
    expect(rowButton(URLAUB.title)).toHaveAttribute('aria-expanded', 'false');
    expect(scrolled).not.toHaveBeenCalled();
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('Nachladen für den Treffer: Ziel gelöscht, keine „nicht gefunden“-Meldung', async () => {
    await renderLoaded();
    backend.fail = true;
    jump(99);
    await settleFrames();
    expect(pendingTarget()).toBeNull();
    expect(toast.error).not.toHaveBeenCalled();
  });

  it('Treffer auf einer Seite, die nur den Ladefehler zeigt: lädt neu und springt', async () => {
    backend.fail = true;
    renderShell();
    await screen.findByText(LOAD_FAILED);
    backend.fail = false;
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
  });

  it('Treffer nach gescheitertem Filterwechsel, die alte Liste steht noch: lädt neu', async () => {
    await renderLoaded();
    backend.fail = true;
    filterMember(2);
    await settleFrames();
    backend.fail = false;
    jump(URLAUB.id);
    await expectJumpedTo(URLAUB);
    expect(memberSelect().value).toBe('2');
  });
});

describe('Seite verlassen, bevor geladen ist', () => {
  it('das Ziel bleibt nicht liegen', async () => {
    const release = hold();
    jump(URLAUB.id);
    const router = renderShell('/blockers', { strict: true });
    await act(() => router.navigate('/'));
    await release();
    expect(pendingTarget()).toBeNull();
    await act(() => router.navigate('/blockers'));
    await waitFor(() => expect(rowButton(URLAUB.title)).toBeDefined());
    await settleFrames();
    expect(rowButton(URLAUB.title)).toHaveAttribute('aria-expanded', 'false');
    expect(scrolled).not.toHaveBeenCalled();
  });

  it('ein inzwischen gesetztes Ziel für eine andere Seite bleibt', async () => {
    const release = hold();
    jump(URLAUB.id);
    const router = renderShell('/blockers');
    const eventProbe = renderHook(() => useJumpTarget('event')).result;
    // In einem Durchgang: Die Seite verschwindet, ohne vorher neu zu rendern.
    await act(async () => {
      setJumpTarget({ kind: 'event', id: 7 });
      await router.navigate('/');
    });
    await release();
    expect(eventProbe.current).toEqual({ kind: 'event', id: 7 });
  });

  it('ein Ladefehler nach dem Verlassen löscht kein neueres Ziel', async () => {
    const release = hold();
    jump(URLAUB.id);
    const router = renderShell('/blockers');
    await act(() => router.navigate('/'));
    const eventProbe = renderHook(() => useJumpTarget('event')).result;
    act(() => setJumpTarget({ kind: 'event', id: 7 }));
    backend.fail = true;
    await release();
    expect(eventProbe.current).toEqual({ kind: 'event', id: 7 });
  });
});

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { addMonths, format } from 'date-fns';
import Events from '@/routes/Events';
import { mockBlocker, mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent } from '@/lib/api';

// Ein Sync kann Termine, Konflikte und Sperren ändern. Die Termine-Seite (Liste und
// Kalender) lädt deshalb bei jedem Sync-Ende neu, ohne Filter, Monat, Fokus, Popup oder
// offene Dialoge anzufassen.

const sync = vi.hoisted(() => ({ on: false }));
const mockListEvents = vi.fn();
const mockListBlockers = vi.fn();
const mockConflicts = vi.fn();
const mockListIcloud = vi.fn();

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: sync.on, caldavSyncError: null }),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(() => undefined) }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
  SettingsProvider: ({ children }: { children: React.ReactNode }) => children,
}));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listEvents: () => mockListEvents() as Promise<unknown>,
      listBlockers: () => mockListBlockers() as Promise<unknown>,
      listMembers: () => Promise.resolve([mockMember]),
      getEventMembersBatch: () => Promise.resolve({ '1': [1] }),
      getEventMembers: () => Promise.resolve([1]),
      getConflictsForEvents: () => mockConflicts() as Promise<unknown>,
      getSendStatusesBatch: () => Promise.resolve({}),
      getEventSendStatus: () => Promise.resolve(null),
      getSettings: () => Promise.resolve({ ...mockSettings, caldav_connected: 1 }),
      checkConflicts: () => Promise.resolve([]),
      listIcloudEvents: () => mockListIcloud() as Promise<unknown>,
      checkIcloudChanges: () => Promise.resolve([]),
    },
  };
});

// Liste (Standard: ohne Vergangene) zeigt nur Zukünftiges.
const FEST: BandEvent = {
  ...mockEvent,
  id: 1,
  title: 'Sommerfest',
  event_type: 'Gig',
  status: 'CONFIRMED',
  location: 'Stadtpark',
  start_at: '2099-06-01T18:00:00.000Z',
  end_at: '2099-06-01T22:00:00.000Z',
};
const PROBE: BandEvent = { ...FEST, id: 2, title: 'Zweite Probe', event_type: 'Probe' };

/** Termin am 15. des Monats `offset` Monate ab heute: im Monatsraster sicher sichtbar. */
function inMonth(offset: number, patch: Partial<BandEvent> = {}): BandEvent {
  const day = format(addMonths(new Date(), offset), 'yyyy-MM');
  return {
    ...FEST,
    start_at: `${day}-15T18:00:00.000Z`,
    end_at: `${day}-15T20:00:00.000Z`,
    ...patch,
  };
}

function tree(view?: 'calendar') {
  return (
    <MemoryRouter>
      <Events defaultView={view} />
    </MemoryRouter>
  );
}

function mount(view?: 'calendar') {
  const user = userEvent.setup();
  const { rerender } = render(tree(view));
  return {
    user,
    startSync() {
      sync.on = true;
      rerender(tree(view));
    },
    async endSync() {
      sync.on = false;
      rerender(tree(view));
      // Neuladen samt der zwei Frames danach abwarten. Nicht in `act`: Dort käme der
      // React-Commit erst nach den Frames.
      const since = Date.now();
      await waitFor(() => expect(Date.now() - since).toBeGreaterThan(150));
    },
  };
}

const newEventButton = () => screen.getByRole('button', { name: 'Neuer Termin' });

beforeEach(() => {
  vi.clearAllMocks();
  sync.on = false;
  mockListEvents.mockResolvedValue([FEST]);
  mockListBlockers.mockResolvedValue([]);
  mockConflicts.mockResolvedValue([]);
});

describe('Termine: Neuladen nach Sync', () => {
  it('lädt beim Einhängen einmal und nach jedem Sync-Ende erneut', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');
    expect(mockListEvents).toHaveBeenCalledTimes(1);

    page.startSync();
    expect(mockListEvents).toHaveBeenCalledTimes(1);

    mockListEvents.mockResolvedValue([FEST, PROBE]);
    await page.endSync();

    expect(screen.getByText('Zweite Probe')).toBeInTheDocument();
    expect(mockListEvents).toHaveBeenCalledTimes(2);
  });

  it('beim Einhängen mitten im Sync wird nicht doppelt geladen', async () => {
    sync.on = true;
    const page = mount();
    await screen.findByText('Sommerfest');
    expect(mockListEvents).toHaveBeenCalledTimes(1);

    await page.endSync();
    expect(mockListEvents).toHaveBeenCalledTimes(2);
  });

  it('Filter bleiben, und die Liste verschwindet beim Neuladen nicht', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');
    const probeChip = within(screen.getByRole('group', { name: 'Typ-Filter' })).getByRole(
      'button',
      { name: 'Probe' },
    );
    await page.user.click(probeChip);

    let answer!: (list: BandEvent[]) => void;
    mockListEvents.mockReturnValue(new Promise((r) => (answer = r)));
    page.startSync();
    await page.endSync();
    expect(screen.getByText('Sommerfest')).toBeInTheDocument();

    await act(async () => {
      answer([FEST, PROBE]);
      await Promise.resolve();
    });
    expect(screen.queryByText('Zweite Probe')).not.toBeInTheDocument();
  });

  it('der Kalender bleibt im gewählten Monat und zeigt den neuen Termin', async () => {
    mockListEvents.mockResolvedValue([]);
    const page = mount('calendar');
    await waitFor(() => expect(mockListEvents).toHaveBeenCalledTimes(1));
    await page.user.click(screen.getByRole('button', { name: 'Vor' }));

    mockListEvents.mockResolvedValue([inMonth(1)]);
    page.startSync();
    await page.endSync();

    expect(screen.getByTitle('Sommerfest')).toBeInTheDocument();
  });

  it('ein offenes Popup zeigt die neuen Daten', async () => {
    mockListEvents.mockResolvedValue([inMonth(0)]);
    const page = mount('calendar');
    await page.user.click(await screen.findByTitle('Sommerfest'));
    expect(within(screen.getByRole('dialog')).getByText('Stadtpark')).toBeInTheDocument();

    mockListEvents.mockResolvedValue([inMonth(0, { location: 'Stadthalle' })]);
    page.startSync();
    await page.endSync();

    expect(within(screen.getByRole('dialog')).getByText('Stadthalle')).toBeInTheDocument();
  });

  it('das Popup schließt, wenn der Termin weg ist, der Fokus geht an „Neuer Termin“', async () => {
    mockListEvents.mockResolvedValue([inMonth(0)]);
    const page = mount('calendar');
    await page.user.click(await screen.findByTitle('Sommerfest'));
    within(screen.getByRole('dialog')).getByRole('button', { name: 'Bearbeiten' }).focus();

    mockListEvents.mockResolvedValue([]);
    page.startSync();
    await page.endSync();

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(newEventButton()).toHaveFocus();
  });

  it('entfällt der fokussierte Popup-Knopf, bleibt das Popup offen und behält den Fokus', async () => {
    mockListEvents.mockResolvedValue([inMonth(0)]);
    const page = mount('calendar');
    await page.user.click(await screen.findByTitle('Sommerfest'));
    within(screen.getByRole('dialog')).getByRole('button', { name: 'Senden' }).focus();

    mockListEvents.mockResolvedValue([inMonth(0, { status: 'CANCELLED' })]);
    page.startSync();
    await page.endSync();

    const popup = screen.getByRole('dialog');
    expect(within(popup).getByRole('button', { name: 'Absage' })).toBeInTheDocument();
    expect(popup).toHaveFocus();
  });

  it('entfällt die fokussierte Zeile, geht der Fokus an „Neuer Termin“', async () => {
    const page = mount();
    const row = (await screen.findByText('Sommerfest')).closest<HTMLElement>('[role="button"]')!;
    row.focus();

    mockListEvents.mockResolvedValue([]);
    page.startSync();
    await page.endSync();

    expect(newEventButton()).toHaveFocus();
  });

  it('bleibt das fokussierte Element, springt nichts, auch nicht von body aus', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');
    const toggle = screen.getByRole('button', { name: 'Vergangene anzeigen' });
    toggle.focus();
    page.startSync();
    await page.endSync();
    expect(toggle).toHaveFocus();

    toggle.blur();
    mockListEvents.mockResolvedValue([]);
    page.startSync();
    await page.endSync();
    expect(document.body).toHaveFocus();
  });

  it('ein gescheitertes Neuladen lässt Termine, Sperren und Konflikte stehen', async () => {
    mockListEvents.mockResolvedValue([inMonth(0)]);
    const day = format(new Date(), 'yyyy-MM');
    mockListBlockers.mockResolvedValue([
      { ...mockBlocker, start_at: `${day}-10T00:00:00.000Z`, end_at: `${day}-10T23:59:59.000Z` },
    ]);
    mockConflicts.mockResolvedValue([
      { eventId: 1, memberId: 1, memberName: 'Max Mustermann', blockerTitle: 'Urlaub' },
    ]);
    const page = mount('calendar');
    await screen.findByTitle('Sommerfest');
    await screen.findByLabelText('Konflikt');
    const blockerMarks = () => screen.queryAllByTitle(/Max Mustermann/).length;
    await waitFor(() => expect(blockerMarks()).toBeGreaterThan(0));
    const before = blockerMarks();

    mockListBlockers.mockRejectedValue('kaputt');
    mockConflicts.mockRejectedValue('kaputt');
    page.startSync();
    await page.endSync();

    expect(screen.getByLabelText('Konflikt')).toBeInTheDocument();
    expect(blockerMarks()).toBe(before);
  });

  it('der offene Absage-Dialog behält Grund und Fokus', async () => {
    const page = mount();
    await screen.findByText('Sommerfest');
    // Das Status-Badge trägt denselben Namen wie der Filterchip, aber mit Chevron.
    const badge = screen
      .getAllByRole('button', { name: 'Bestätigt' })
      .find((b) => b.querySelector('svg'))!;
    await page.user.click(badge);
    await page.user.click(await screen.findByRole('menuitem', { name: 'Abgesagt' }));
    const reason = within(await screen.findByRole('alertdialog')).getByRole('textbox');
    await page.user.type(reason, 'Sänger krank');

    mockListEvents.mockResolvedValue([{ ...FEST, title: 'Vom Sync umbenannt' }]);
    page.startSync();
    await page.endSync();

    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    expect(reason).toHaveValue('Sänger krank');
    expect(reason).toHaveFocus();
  });

  it('der offene Termin-Dialog behält die getippte Eingabe', async () => {
    const page = mount();
    await page.user.click(await screen.findByText('Sommerfest'));
    const title = await screen.findByDisplayValue('Sommerfest');
    await page.user.clear(title);
    await page.user.type(title, 'Mein Entwurf');

    mockListEvents.mockResolvedValue([{ ...FEST, title: 'Vom Sync umbenannt' }]);
    page.startSync();
    await page.endSync();

    expect(title).toHaveValue('Mein Entwurf');
    expect(title).toHaveFocus();
  });
});

// Das Neuladen kann den Terminbalken neu einhängen (anderer Tag) oder verschieben (ein
// früherer Termin darüber). Das Popup bleibt offen und zeigt auf den Balken von jetzt.
describe('Termine: Popup beim Neuladen am Balken halten', () => {
  /** Jede Tageszelle hat ihre eigene Höhe, jede Zeile darin ein Pixel mehr. */
  function barTop(bar: Element): number {
    const cells = [...document.querySelectorAll('[role="gridcell"]')];
    const cell = bar.closest('[role="gridcell"]');
    if (!cell) return 0;
    return cells.indexOf(cell) * 100 + [...bar.parentElement!.children].indexOf(bar);
  }
  // Der Anker ist der 0 px hohe Platzhalter, an dem das Popup hängt.
  const anchorTop = () =>
    [...document.querySelectorAll<HTMLElement>('span[style*="position: fixed"]')].find(
      (span) => span.style.height === '0px',
    )!.style.top;

  beforeEach(() => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: HTMLElement,
    ) {
      // Der Platzhalter des Popups misst, wo er steht. Balken messen nach Zelle und Zeile.
      const isAnchor = this.style.height === '0px' && this.style.position === 'fixed';
      let top = 0;
      if (isAnchor) top = parseFloat(this.style.top) || 0;
      else if (this.getAttribute('role') === 'button') top = barTop(this);
      return { top, bottom: top, left: 0, right: 0, width: 10, height: 0, x: 0, y: top } as DOMRect;
    });
  });
  afterEach(() => {
    vi.restoreAllMocks();
  });

  const day16 = () => {
    const day = format(new Date(), 'yyyy-MM');
    return inMonth(0, { start_at: `${day}-16T18:00:00.000Z`, end_at: `${day}-16T20:00:00.000Z` });
  };

  /** Wo Radix das Popup tatsächlich hinzeichnet, nicht nur wo sein Platzhalter steht. */
  // Abstand zum Balken: 6 px `sideOffset`, ohne Platz in jsdom nach oben geklappt.
  const popupGap = (bar: Element) => {
    const wrapper = document.querySelector<HTMLElement>('[data-radix-popper-content-wrapper]')!;
    const y = parseFloat(wrapper.style.transform.split(',')[1] ?? '');
    return Math.abs(y - barTop(bar));
  };

  async function open(by: 'mouse' | 'keyboard') {
    mockListEvents.mockResolvedValue([inMonth(0)]);
    const page = mount('calendar');
    const bar = await screen.findByTitle('Sommerfest');
    if (by === 'mouse') {
      await page.user.click(bar);
    } else {
      bar.focus();
      await page.user.keyboard('{Enter}');
    }
    await screen.findByRole('dialog');
    expect(anchorTop()).toBe(`${barTop(bar)}px`);
    return { page, bar };
  }

  it.each(['mouse', 'keyboard'] as const)(
    'neu eingehängter Balken (%s): Popup offen, Fokus drin, Anker am neuen Balken',
    async (by) => {
      const { page, bar } = await open(by);
      await waitFor(() => expect(popupGap(bar)).toBe(6));

      mockListEvents.mockResolvedValue([day16()]);
      page.startSync();
      await page.endSync();

      const next = screen.getByTitle('Sommerfest');
      expect(next).not.toBe(bar);
      const popup = screen.getByRole('dialog');
      expect(popup.contains(document.activeElement)).toBe(true);
      await waitFor(() => expect(anchorTop()).toBe(`${barTop(next)}px`));
      await waitFor(() => expect(popupGap(next)).toBe(6));
    },
  );

  it.each(['mouse', 'keyboard'] as const)(
    'verschobener Balken (%s): der Anker wandert mit',
    async (by) => {
      const { page, bar } = await open(by);
      const before = barTop(bar);
      await waitFor(() => expect(popupGap(bar)).toBe(6));

      mockListEvents.mockResolvedValue([
        inMonth(0),
        inMonth(0, {
          id: 7,
          title: 'Davor',
          start_at: inMonth(0).start_at.replace('T18:', 'T09:'),
        }),
      ]);
      page.startSync();
      await page.endSync();

      expect(barTop(bar)).not.toBe(before);
      await waitFor(() => expect(anchorTop()).toBe(`${barTop(bar)}px`));
      await waitFor(() => expect(popupGap(bar)).toBe(6));
      expect(screen.getByRole('dialog').contains(document.activeElement)).toBe(true);
    },
  );

  it('ohne neuen Balken bleibt das Popup offen an der letzten Stelle', async () => {
    const { page, bar } = await open('mouse');
    const before = anchorTop();

    mockListEvents.mockResolvedValue([inMonth(3)]);
    page.startSync();
    await page.endSync();

    expect(bar.isConnected).toBe(false);
    expect(screen.getByRole('dialog').contains(document.activeElement)).toBe(true);
    expect(anchorTop()).toBe(before);
  });
});

describe('Termine: iCloud-Chip per Tastatur', () => {
  async function openImportCalendar() {
    const day = format(new Date(), 'yyyy-MM');
    mockListIcloud.mockResolvedValue([
      {
        id: 1,
        uid: 'u',
        title: 'Cloudtermin',
        startAt: `${day}-15T18:00:00.000Z`,
        endAt: `${day}-15T20:00:00.000Z`,
        location: null,
        description: null,
        forwardedEventId: null,
      },
    ]);
    const page = mount();
    await page.user.click(screen.getByRole('button', { name: 'iCloud-Import' }));
    await screen.findByText('Cloudtermin');
    await page.user.click(screen.getAllByRole('button', { name: 'Kalender' })[1]);
    return page;
  }

  it.each(['{Enter}', ' '])('„%s“ auf der Auswahlbox wählt nur aus', async (key) => {
    const page = await openImportCalendar();
    screen.getByRole('button', { name: 'Auswählen' }).focus();
    await page.user.keyboard(key);

    expect(screen.getByText('1 Termine ausgewählt')).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('Enter öffnet den Termin-Dialog und er bleibt offen', async () => {
    const page = await openImportCalendar();
    (await screen.findByTitle('Cloudtermin')).focus();
    await page.user.keyboard('{Enter}');

    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(screen.getByDisplayValue('Cloudtermin')).toBeInTheDocument();
  });
});

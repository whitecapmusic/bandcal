import { describe, it, expect, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
// Die schweren Abhängigkeiten schon beim Einsammeln laden, nicht in der Testzeit.
// Die Seiten zieht AppShell nicht mit.
import '@/components/layout/AppShell';
import { lazyWithPreload } from '@/lib/lazyWithPreload';

// Verdrahtung der Routen in App.tsx (D-15). Die Seiten sind Platzhalter, die
// zählen, wann ihr Modul angefordert wird. Der Header bleibt leer, weil der echte
// selbst Seitentitel wie „Mitglieder“ zeigt.
const pages = vi.hoisted(() => {
  const loads = { members: 0 };
  let releaseMembers!: () => void;
  const membersGate = new Promise<void>((resolve) => {
    releaseMembers = resolve;
  });
  let announceMembersRequest!: () => void;
  const membersRequested = new Promise<void>((resolve) => {
    announceMembersRequest = resolve;
  });
  return { loads, membersGate, releaseMembers, membersRequested, announceMembersRequest };
});

vi.mock('@/routes/Dashboard', () => ({ default: () => <p>Dashboard-Platzhalter</p> }));
vi.mock('@/routes/Members', async () => {
  pages.loads.members += 1;
  pages.announceMembersRequest();
  await pages.membersGate;
  return { default: () => <p>Mitglieder-Platzhalter</p> };
});
vi.mock('@/routes/Events', () => ({
  default: ({ defaultView }: { defaultView?: string }) => (
    <p>Termine-Platzhalter: {defaultView ?? 'ohne Vorgabe'}</p>
  ),
}));
vi.mock('@/routes/Sperrtermine', () => ({ default: () => <p>Sperrtermine-Platzhalter</p> }));
vi.mock('@/routes/Settings', () => ({ default: () => <p>Einstellungen-Platzhalter</p> }));

// Der echte Baustein, nur mitgezählt: Mit reinem `lazy` in App.tsx wäre jede Seite
// beim ersten Öffnen kurz leer (D-21), ohne dass es hier auffiele.
vi.mock('@/lib/lazyWithPreload', { spy: true });

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));
vi.mock('@/components/layout/Sidebar', () => ({ default: () => <nav>Shell-Marker</nav> }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({ triggerFullSync: vi.fn(), isSyncing: false }),
}));
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getStartupStatus: () => Promise.reject(new Error('nicht verfügbar')),
    },
  };
});
vi.mock('@/components/icloud/IcloudTransferDialog', () => ({ IcloudTransferDialog: () => null }));

async function renderApp(hash: string) {
  const { default: App } = await import('@/App');
  window.location.hash = hash;
  render(<App />);
}

async function underFakeTimers(run: () => Promise<void>) {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
  try {
    await run();
  } finally {
    // Verwirft auch den Vorlade-Timer, falls er noch nicht abgelaufen ist.
    vi.useRealTimers();
  }
}

// Reihenfolge zählt: Die ersten Tests teilen sich eine App-Instanz, deren
// Vorlade-Timer nie abläuft. Je Seite darf nur ein Import unterwegs sein, denn
// Vitest liefert bei einem zweiten während eines offenen Mocks das echte Modul.
describe('App: Lazy-Routen', () => {
  it('fordert die Seite Mitglieder nicht schon beim Start an', async () => {
    await underFakeTimers(async () => {
      // Bei statischem Import würde das Modul schon mit App angefordert, und der
      // Import von App bliebe an der Sperre hängen.
      const first = await Promise.race([
        import('@/App').then(() => 'App'),
        pages.membersRequested.then(() => 'Mitglieder'),
      ]);
      expect(first).toBe('App');
      expect(lazyWithPreload).toHaveBeenCalledTimes(4);

      await vi.advanceTimersByTimeAsync(499);
      await vi.dynamicImportSettled();
      expect(pages.loads.members).toBe(0);
    });
  });

  it('leert den Inhaltsbereich, solange die Seite Mitglieder lädt', async () => {
    await renderApp('#/');
    expect(await screen.findByText('Dashboard-Platzhalter')).toBeInTheDocument();

    window.location.hash = '#/members';

    await waitFor(() =>
      expect(screen.queryByText('Dashboard-Platzhalter')).not.toBeInTheDocument(),
    );
    expect(screen.getByText('Shell-Marker')).toBeVisible();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.queryByText('Mitglieder-Platzhalter')).not.toBeInTheDocument();

    pages.releaseMembers();

    expect(await screen.findByText('Mitglieder-Platzhalter')).toBeInTheDocument();
  });

  it.each([
    ['#/events', 'Termine-Platzhalter: ohne Vorgabe'],
    ['#/calendar', 'Termine-Platzhalter: calendar'],
    ['#/blockers', 'Sperrtermine-Platzhalter'],
    ['#/settings', 'Einstellungen-Platzhalter'],
  ])('zeigt unter %s die passende Seite', async (hash, text) => {
    // Erst zur Startseite: Der Router steht noch auf der Seite des vorigen Tests,
    // und deren Inhalt darf hier nicht mitzählen.
    await renderApp('#/');
    expect(await screen.findByText('Dashboard-Platzhalter')).toBeInTheDocument();

    window.location.hash = hash;

    expect(await screen.findByText(text)).toBeInTheDocument();
  });

  // Braucht eine frische App und muss deshalb zuletzt laufen.
  it('lädt alle vier Seiten erst 500 ms nach dem Start vor', async () => {
    const loads = { Members: 0, Events: 0, Sperrtermine: 0, Settings: 0 };
    const none = { ...loads };
    vi.resetModules();
    for (const page of Object.keys(loads) as (keyof typeof loads)[]) {
      vi.doMock(`@/routes/${page}`, () => {
        loads[page] += 1;
        return { default: () => null };
      });
    }

    await underFakeTimers(async () => {
      await import('@/App');
      await vi.advanceTimersByTimeAsync(499);
      await vi.dynamicImportSettled();
      expect(loads).toEqual(none);

      await vi.advanceTimersByTimeAsync(1);
    });

    await waitFor(() =>
      expect(loads).toEqual({ Members: 1, Events: 1, Sperrtermine: 1, Settings: 1 }),
    );
  });
});

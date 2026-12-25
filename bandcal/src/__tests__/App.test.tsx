import { describe, it, expect, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
// Die schweren Abhängigkeiten schon beim Einsammeln laden, nicht in der Testzeit.
// Die Seiten zieht AppShell nicht mit.
import '@/components/layout/AppShell';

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
vi.mock('@/routes/Events', () => ({ default: () => <p>Termine-Platzhalter</p> }));
vi.mock('@/routes/Sperrtermine', () => ({ default: () => <p>Sperrtermine-Platzhalter</p> }));
vi.mock('@/routes/Settings', () => ({ default: () => <p>Einstellungen-Platzhalter</p> }));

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

  // Braucht eine frische App und muss deshalb zuletzt laufen.
  it('lädt die Seite Mitglieder 500 ms nach dem Start vor', async () => {
    const loads = { members: 0 };
    vi.resetModules();
    vi.doMock('@/routes/Members', () => {
      loads.members += 1;
      return { default: () => null };
    });

    await underFakeTimers(async () => {
      await import('@/App');
      await vi.advanceTimersByTimeAsync(499);
      await vi.dynamicImportSettled();
      expect(loads.members).toBe(0);

      await vi.advanceTimersByTimeAsync(1);
    });

    await waitFor(() => expect(loads.members).toBe(1));
  });
});

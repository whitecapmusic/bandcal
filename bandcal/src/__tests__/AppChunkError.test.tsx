import { describe, it, expect, vi } from 'vitest';
import { render, screen, within } from '@testing-library/react';
// Die schweren Abhängigkeiten schon beim Einsammeln laden, nicht in der Testzeit.
import '@/components/layout/AppShell';

// Eigene Datei, weil `React.lazy` eine Ablehnung behält.
const pages = vi.hoisted(() => ({ membersRequests: 0 }));

vi.mock('@/routes/Members', () => {
  pages.membersRequests += 1;
  throw new Error('Chunk nicht ladbar');
});
// Alle übrigen Seiten ersetzen, sonst lädt das Vorladen die echten samt Abhängigkeiten.
vi.mock('@/routes/Dashboard', () => ({ default: () => <p>Dashboard-Platzhalter</p> }));
vi.mock('@/routes/Events', () => ({ default: () => <p>Termine-Platzhalter</p> }));
vi.mock('@/routes/Sperrtermine', () => ({ default: () => <p>Sperrtermine-Platzhalter</p> }));
vi.mock('@/routes/Settings', () => ({ default: () => <p>Einstellungen-Platzhalter</p> }));

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));
// Sichtbarer Marker der Shell: Die äußere Grenze in App.tsx zeigt denselben Fehlertext.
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

describe('App: Seite lässt sich nicht laden', () => {
  it('zeigt „Neu laden“ im Inhaltsbereich und lässt die Seitenleiste stehen', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => {});

    // Erst läuft das Vorladen ins Leere, danach wird die Seite geöffnet.
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    let App: React.ComponentType;
    try {
      ({ default: App } = await import('@/App'));
      await vi.advanceTimersByTimeAsync(500);
      await vi.dynamicImportSettled();
    } finally {
      vi.useRealTimers();
    }
    expect(pages.membersRequests).toBeGreaterThan(0);

    window.location.hash = '#/members';
    render(<App />);

    const alert = await screen.findByRole('alert');
    expect(screen.getByRole('main')).toContainElement(alert);
    expect(within(alert).getByRole('button', { name: 'Neu laden' })).toBeInTheDocument();
    expect(screen.getByText('Shell-Marker')).toBeVisible();
  });
});

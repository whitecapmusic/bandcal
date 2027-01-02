import { describe, it, expect, vi, beforeEach } from 'vitest';
import { useSyncExternalStore } from 'react';
import { render, screen, act, fireEvent } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import Header from '@/components/layout/Header';

// UX-11, D-20: Sync- und Theme-Symbole liegen übereinander und blenden per CSS über.
// Dafür müssen Knopf und Symbole beim Wechsel dieselben Elemente bleiben.
const sync = vi.hoisted(() => ({ running: false, listeners: new Set<() => void>() }));
const mockTriggerFullSync = vi.fn();
const mockCancel = vi.fn();
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({
    isSyncing: useSyncExternalStore(
      (listener) => {
        sync.listeners.add(listener);
        return () => sync.listeners.delete(listener);
      },
      () => sync.running,
    ),
    lastSyncAt: null,
    triggerFullSync: mockTriggerFullSync,
    cancel: mockCancel,
  }),
}));

// Automatischer Mail-Versand ist an, der Klick öffnet also die Rückfrage.
vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: { smtp_host: 'smtp.example.org', caldav_connected: 1, auto_send_mail_on_sync: 1 },
  }),
}));

const theme = vi.hoisted(() => ({ current: 'dark' as 'dark' | 'light' }));
vi.mock('@/hooks/useTheme', () => ({
  useTheme: () => ({ theme: theme.current, toggle: vi.fn() }),
}));

function setSyncing(running: boolean) {
  act(() => {
    sync.running = running;
    sync.listeners.forEach((listener) => listener());
  });
}

function renderHeader() {
  return render(
    <MemoryRouter>
      <Header />
    </MemoryRouter>,
  );
}

const syncButton = () => screen.getByRole('button', { name: 'Alle Feeds synchronisieren' });
const cancelButton = () =>
  screen.getByRole('button', { name: 'Laufende Synchronisation abbrechen' });

/** Die beiden übereinanderliegenden Symbole eines Knopfs. */
function icons(button: HTMLElement, first: string, second: string) {
  const all = button.querySelectorAll('svg');
  expect(all).toHaveLength(2);
  const pair = [first, second].map((name) => button.querySelector(`svg.lucide-${name}`)!);
  for (const icon of pair) {
    expect(icon).not.toBeNull();
    expect(icon).toHaveClass('icon-crossfade', 'absolute');
    expect(icon.parentElement).toHaveAttribute('aria-hidden', 'true');
    expect(icon.parentElement).toHaveClass('relative');
  }
  return pair;
}

function expectVisible(shown: Element, hidden: Element) {
  expect(shown).toHaveClass('opacity-100', 'scale-100');
  expect(shown).not.toHaveClass('opacity-0');
  expect(hidden).toHaveClass('opacity-0', 'scale-75');
  expect(hidden).not.toHaveClass('opacity-100');
}

beforeEach(() => {
  vi.clearAllMocks();
  sync.running = false;
  theme.current = 'dark';
});

describe('Header: Sync-Knopf', () => {
  it('öffnet in Ruhe die Rückfrage', () => {
    renderHeader();

    expect(syncButton()).toHaveTextContent('Alle Feeds synchen');
    fireEvent.click(syncButton());

    expect(screen.getByRole('alertdialog')).toBeInTheDocument();
    expect(mockTriggerFullSync).not.toHaveBeenCalled();
    expect(mockCancel).not.toHaveBeenCalled();
  });

  it('nennt in der Rückfrage auch die Absagen in BandCal und per E-Mail', () => {
    renderHeader();

    fireEvent.click(syncButton());

    expect(screen.getByRole('alertdialog')).toHaveAccessibleDescription(
      /werden in BandCal abgesagt\. Dafür gehen Absagen per E-Mail raus/,
    );
  });

  it('bleibt während des Syncs dasselbe Element und bricht beim Klick ab', () => {
    renderHeader();
    const button = syncButton();

    setSyncing(true);

    expect(cancelButton()).toBe(button);
    expect(button).toHaveTextContent('Abbrechen');
    expect(button).not.toHaveTextContent('Alle Feeds synchen');
    fireEvent.click(button);
    expect(mockCancel).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('behält den Fokus beim Start und beim Ende des Syncs', () => {
    renderHeader();
    syncButton().focus();

    setSyncing(true);
    expect(document.activeElement).toBe(cancelButton());

    setSyncing(false);
    expect(document.activeElement).toBe(syncButton());
  });

  it('blendet zwischen den beiden Symbolen über', () => {
    renderHeader();
    const [refresh, cross] = icons(syncButton(), 'refresh-cw', 'x');
    expectVisible(refresh, cross);

    setSyncing(true);

    const [refreshAfter, crossAfter] = icons(cancelButton(), 'refresh-cw', 'x');
    expect(refreshAfter).toBe(refresh);
    expect(crossAfter).toBe(cross);
    expectVisible(cross, refresh);
  });

  it('behält den Innenabstand eines Knopfs mit Symbol', () => {
    renderHeader();

    // has-[>svg] greift nicht mehr, seit die Symbole in einer Hülle liegen.
    expect(syncButton()).toHaveClass('px-2.5');
    expect(syncButton()).not.toHaveClass('px-3');
  });
});

describe('Header: Theme-Knopf', () => {
  it.each([
    ['dark', 'Zu Hellmodus wechseln', 'sun', 'moon'],
    ['light', 'Zu Dunkelmodus wechseln', 'moon', 'sun'],
  ] as const)('zeigt bei "%s" genau ein Symbol', (current, name, shown, hidden) => {
    theme.current = current;
    renderHeader();

    const [visible, invisible] = icons(screen.getByRole('button', { name }), shown, hidden);

    expectVisible(visible, invisible);
  });
});

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, act } from '@testing-library/react';
import { createMemoryRouter, RouterProvider, useLocation } from 'react-router';
import { Dialog } from 'radix-ui';
import AppShell from '@/components/layout/AppShell';

// Seam-Test UI-01: echter AppShell-keydown-Handler + echter Radix Dialog +
// Memory-Router. Nur Sidebar/Header (irrelevant) und der Sync-Hook (Spy fuer
// triggerFullSync) sind gestubbt.
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), custom: vi.fn() },
}));
vi.mock('@/components/layout/Sidebar', () => ({ default: () => null }));
vi.mock('@/components/layout/Header', () => ({ default: () => null }));
vi.mock('@/components/ui/sonner', () => ({ Toaster: () => null }));

const mockTriggerFullSync = vi.fn();
vi.mock('@/hooks/useSyncState', () => ({
  SyncProvider: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  useSyncState: () => ({ triggerFullSync: mockTriggerFullSync }),
}));

function LocationProbe() {
  const loc = useLocation();
  return <div data-testid="loc">{loc.pathname + loc.search}</div>;
}

function HomePage({ open }: { open: boolean }) {
  return (
    <div>
      <LocationProbe />
      <Dialog.Root open={open}>
        <Dialog.Portal>
          <Dialog.Content aria-describedby={undefined}>
            <Dialog.Title>Test-Dialog</Dialog.Title>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </div>
  );
}

function renderShell(dialogOpen: boolean) {
  const router = createMemoryRouter(
    [
      {
        path: '/',
        element: <AppShell />,
        children: [
          { index: true, element: <HomePage open={dialogOpen} /> },
          { path: 'members', element: <LocationProbe /> },
          { path: 'events', element: <LocationProbe /> },
        ],
      },
    ],
    { initialEntries: ['/'] },
  );
  render(<RouterProvider router={router} />);
  return router;
}

function pressCtrl(key: string): KeyboardEvent {
  const ev = new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true, cancelable: true });
  act(() => {
    document.body.dispatchEvent(ev);
  });
  return ev;
}

describe('AppShell Tastenkuerzel (UI-01)', () => {
  beforeEach(() => {
    mockTriggerFullSync.mockReset();
  });

  it('(a) Ctrl+2 navigiert nicht, solange ein Dialog offen ist', async () => {
    const router = renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = pressCtrl('2');
    expect(router.state.location.pathname).toBe('/');
    expect(ev.defaultPrevented).toBe(true);
  });

  it('(b) Ctrl+S loest bei offenem Dialog keinen Sync aus', async () => {
    renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = pressCtrl('s');
    expect(mockTriggerFullSync).not.toHaveBeenCalled();
    expect(ev.defaultPrevented).toBe(true);
  });

  it('(c) Ctrl+2 navigiert, Ctrl+N und Ctrl+S wirken ohne offenen Dialog wie zuvor', async () => {
    const router = renderShell(false);
    await screen.findByTestId('loc');
    pressCtrl('2');
    expect(router.state.location.pathname).toBe('/members');
    pressCtrl('n');
    expect(router.state.location.pathname + router.state.location.search).toBe('/events?new=true');
    pressCtrl('s');
    expect(mockTriggerFullSync).toHaveBeenCalledWith(false);
  });

  it('(d) Ctrl+C im offenen Dialog wird nicht verhindert', async () => {
    renderShell(true);
    await screen.findByText('Test-Dialog');
    const ev = pressCtrl('c');
    expect(ev.defaultPrevented).toBe(false);
  });

  it('(e) Ctrl+N bei offenem Dialog navigiert nicht', async () => {
    const router = renderShell(true);
    await screen.findByText('Test-Dialog');
    pressCtrl('n');
    expect(router.state.location.pathname).toBe('/');
  });
});

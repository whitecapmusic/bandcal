import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import Sidebar from '@/components/layout/Sidebar';

const sidebar = vi.hoisted(() => ({ collapsed: false }));
vi.mock('@/hooks/useSidebar', () => ({
  useSidebar: () => ({ collapsed: sidebar.collapsed, toggle: vi.fn() }),
}));

beforeAll(() => {
  // Radix positioniert den Tooltip mit ResizeObserver, den jsdom nicht liefert.
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

const labels = ['Dashboard', 'Mitglieder', 'Sperrtermine', 'Termine', 'Kalender', 'Einstellungen'];
const activeClasses = ['text-sidebar-accent', 'bg-sidebar-accent/10'];

function renderSidebar(path: string) {
  return render(
    <MemoryRouter initialEntries={[path]}>
      <Sidebar />
    </MemoryRouter>,
  );
}

const link = (name: string) => screen.getByRole('link', { name });

// Tooltip-Trigger und NavLink teilen sich ein Element: die Klassen-Funktion darf
// dabei nicht als Zeichenkette im class-Attribut landen.
describe('Sidebar: Navigationseinträge', () => {
  beforeEach(() => {
    sidebar.collapsed = false;
  });

  it('kein class-Attribut enthält den Quelltext der Klassen-Funktion', () => {
    renderSidebar('/members');
    for (const label of labels) {
      expect(link(label).getAttribute('class')).not.toMatch(/=>|isActive|cn\)?\(/);
    }
  });

  it.each([
    ['/', 'Dashboard'],
    ['/members', 'Mitglieder'],
  ])('auf %s ist genau %s hervorgehoben', (path, activeLabel) => {
    renderSidebar(path);
    for (const label of labels) {
      const item = link(label);
      if (label === activeLabel) {
        expect(item).toHaveClass(...activeClasses);
        expect(item).not.toHaveClass('text-sidebar-foreground/70');
        expect(item).toHaveAttribute('aria-current', 'page');
      } else {
        expect(item).toHaveClass('text-sidebar-foreground/70');
        for (const name of activeClasses) expect(item).not.toHaveClass(name);
        expect(item).not.toHaveAttribute('aria-current');
      }
    }
  });

  it('jeder Eintrag ist relative, damit der Akzentbalken in der Zeile bleibt', () => {
    renderSidebar('/members');
    for (const label of labels) expect(link(label)).toHaveClass('relative');
    expect(link('Mitglieder').querySelector('span.absolute')).not.toBeNull();
    expect(link('Dashboard').querySelector('span.absolute')).toBeNull();
  });

  it('ausgeklappt zentriert nichts, eingeklappt ist jeder Eintrag zentriert', () => {
    const view = renderSidebar('/members');
    for (const label of labels) {
      expect(link(label)).toHaveClass('px-4');
      expect(link(label)).not.toHaveClass('justify-center');
      expect(link(label)).not.toHaveAttribute('aria-label');
    }
    view.unmount();

    sidebar.collapsed = true;
    renderSidebar('/members');
    for (const label of labels) {
      expect(link(label)).toHaveClass('justify-center', 'px-0');
      expect(link(label)).not.toHaveClass('px-4');
      expect(link(label)).toHaveAttribute('aria-label', label);
      expect(link(label)).toHaveTextContent(/^$/);
    }
  });

  it.each([
    [false, 'Ctrl+1'],
    [true, 'Dashboard (Ctrl+1)'],
  ])(
    'Tastaturfokus öffnet den Tooltip und verknüpft ihn (eingeklappt: %s)',
    async (collapsed, text) => {
      sidebar.collapsed = collapsed;
      const user = userEvent.setup();
      renderSidebar('/members');

      await user.tab();
      expect(link('Dashboard')).toHaveFocus();
      const tooltip = await screen.findByRole('tooltip');
      expect(tooltip).toHaveTextContent(text);
      expect(link('Dashboard')).toHaveAttribute('aria-describedby', tooltip.id);
    },
  );

  it('Hover öffnet den Tooltip', async () => {
    const user = userEvent.setup();
    renderSidebar('/members');

    await user.hover(link('Termine'));
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Ctrl+4');
  });
});

import { describe, it, expect, vi, beforeAll, beforeEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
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
    [false, 'Strg+1'],
    [true, 'Dashboard (Strg+1)'],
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
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Strg+4');
  });
});

// D-28: die Übersicht aller Tastenkürzel ist über einen sichtbaren Knopf abrufbar.
describe('Sidebar: Tastenkürzel', () => {
  const button = () => screen.getByRole('button', { name: 'Tastenkürzel' });
  const dialog = () => screen.getByRole('dialog', { name: 'Tastenkürzel' });
  /** Zeilen der Übersicht als [Taste, Beschriftung]. */
  const rows = () =>
    Array.from(dialog().querySelectorAll('dt'), (term) => [
      term.querySelector('kbd')?.textContent,
      term.nextElementSibling?.textContent,
    ]);

  beforeEach(() => {
    sidebar.collapsed = false;
  });

  it.each([false, true])(
    'der Knopf ist per Tab erreichbar (eingeklappt: %s)',
    async (collapsed) => {
      sidebar.collapsed = collapsed;
      const user = userEvent.setup();
      renderSidebar('/members');

      for (let i = 0; i <= labels.length; i += 1) await user.tab();
      expect(button()).toHaveFocus();
    },
  );

  it('eingeklappt zeigt der Knopf einen Tooltip', async () => {
    sidebar.collapsed = true;
    const user = userEvent.setup();
    renderSidebar('/members');

    await user.hover(button());
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Tastenkürzel');
  });

  it('der Klick öffnet die Übersicht mit je einer Zeile pro Kürzel', async () => {
    const user = userEvent.setup();
    renderSidebar('/members');
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    await user.click(button());
    expect(within(dialog()).getByRole('heading', { name: 'Tastenkürzel' })).toBeInTheDocument();
    expect(rows()).toEqual([
      ['Strg+1', 'Dashboard'],
      ['Strg+2', 'Mitglieder'],
      ['Strg+3', 'Sperrtermine'],
      ['Strg+4', 'Termine'],
      ['Strg+5', 'Kalender'],
      ['Strg+6', 'Einstellungen'],
      ['Strg+N', 'Neuer Termin'],
      ['Strg+S', 'Synchronisieren, ohne E-Mails'],
      ['Strg+F', 'Suchen'],
      ['Alt+T', 'Zur Meldung springen'],
      ['Esc', 'Dialog schließen'],
    ]);
  });

  it('Esc schließt, der Fokus liegt wieder auf dem Knopf', async () => {
    const user = userEvent.setup();
    renderSidebar('/members');

    await user.click(button());
    expect(dialog()).toContainElement(document.activeElement as HTMLElement);
    await user.keyboard('{Escape}');

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    await waitFor(() => expect(button()).toHaveFocus());
  });

  it('jede Seite hat in der Übersicht dieselbe Nummer wie in der Seitenleiste', async () => {
    sidebar.collapsed = true;
    const user = userEvent.setup();
    renderSidebar('/members');

    // Erst die Tooltips lesen: hinter dem offenen Dialog sind die Links verborgen.
    const fromSidebar: string[][] = [];
    for (const label of labels) {
      await user.tab();
      expect(link(label)).toHaveFocus();
      const tooltip = await screen.findByRole('tooltip');
      const match = /^(.+) \((.+)\)$/.exec(tooltip.textContent ?? '');
      fromSidebar.push([match?.[2] ?? '', match?.[1] ?? '']);
    }

    await user.click(button());
    expect(rows().slice(0, labels.length)).toEqual(fromSidebar);
  });
});

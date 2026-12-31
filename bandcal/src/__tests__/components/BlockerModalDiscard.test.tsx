import { useState } from 'react';
import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, fireEvent, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { BatchForwardDialog } from '@/components/icloud/BatchForwardDialog';
import { MemberModal } from '@/components/members/MemberModal';
import { mockBlocker, mockMember, mockMemberManager } from '@/__tests__/fixtures/fixtures';
import type { Blocker, ICloudEvent, Member, MemberFeed } from '@/lib/api';

// D-11/G9: Eingaben gehen nur mit Zustimmung verloren, weder durch einen Schließweg noch durch
// einen Klick auf eine Meldung.

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
// Die Feed-Liste bräuchte den SyncProvider und spielt für das Schließen keine Rolle.
vi.mock('@/components/members/FeedChipList', () => ({ FeedChipList: () => null }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

const mockCreateBlocker = vi.fn();
const mockUpdateBlocker = vi.fn();
const mockListMembers = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      createBlocker: (...args: unknown[]) => mockCreateBlocker(...args) as Promise<unknown>,
      updateBlocker: (...args: unknown[]) => mockUpdateBlocker(...args) as Promise<unknown>,
      listMembers: () => mockListMembers() as Promise<Member[]>,
    },
  };
});

const PROMPT = 'Änderungen verwerfen?';

/** Radix hängt seinen „Klick daneben“-Listener erst in einem `setTimeout(0)` an. */
const tick = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

// Stabile Referenzen: der Formular-Hook setzt bei neuem `initialDate` alles zurück.
const initialDate = new Date(2026, 2, 20);
const members = [mockMember];

let toaster: HTMLElement;

const toastButton = () => {
  const button = toaster.querySelector('button');
  if (!button) throw new Error('Meldung fehlt');
  return button;
};

function overlay(): Element {
  const element = document.querySelector('.bg-black\\/50');
  if (!element) throw new Error('Overlay fehlt');
  return element;
}

/**
 * Meldung ohne `pointer-events-auto`: Über einem offenen Dialog geht der echte Klick durch sie
 * hindurch, Ziel ist das Overlay. Nur die Fläche verrät, dass die Meldung gemeint war.
 * jsdom hat kein Layout, deshalb ist das Rechteck vorgegeben.
 */
function showToast(attributes: Record<string, string> = {}, width = 300, height = 60) {
  const li = document.createElement('li');
  const all = {
    'data-sonner-toast': '',
    'data-visible': 'true',
    'data-removed': 'false',
    ...attributes,
  };
  Object.entries(all).forEach(([name, value]) => li.setAttribute(name, value));
  li.getBoundingClientRect = () =>
    ({ left: 700, top: 500, width, height, right: 700 + width, bottom: 500 + height }) as DOMRect;
  toaster.appendChild(li);
}

const ON_TOAST = { clientX: 850, clientY: 530 };
const BESIDE_TOAST = { clientX: 650, clientY: 530 };

/** Ein `MouseEvent`, weil jsdom die Koordinaten eines `pointerdown` sonst verwirft. */
const pointerDownAt = (target: Element, point: { clientX: number; clientY: number }) =>
  fireEvent(target, new MouseEvent('pointerdown', { bubbles: true, cancelable: true, ...point }));

beforeAll(() => {
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
});

beforeEach(() => {
  vi.clearAllMocks();
  mockCreateBlocker.mockResolvedValue({ totalInserted: 1, truncated: false });
  mockUpdateBlocker.mockResolvedValue(undefined);
  mockListMembers.mockResolvedValue([mockMember, mockMemberManager]);
  toaster = document.createElement('ol');
  toaster.setAttribute('data-sonner-toaster', 'true');
  toaster.innerHTML = '<li><button type="button">Rückgängig</button></li>';
  document.body.appendChild(toaster);
});

afterEach(() => {
  toaster.remove();
});

const titleInput = () => screen.getByLabelText(/^Titel/);

function typeTitle(value: string) {
  fireEvent.change(titleInput(), { target: { value } });
}

async function renderModal(editBlocker: Blocker | null = null) {
  const onOpenChange = vi.fn();
  const onSaved = vi.fn();
  const modal = (open: boolean) => (
    <BlockerModal
      open={open}
      onOpenChange={onOpenChange}
      editBlocker={editBlocker}
      initialDate={initialDate}
      members={members}
      prefilledMemberId={mockMember.id}
      onSaved={onSaved}
    />
  );
  const view = render(modal(true));
  await tick();
  return { onOpenChange, setOpen: (open: boolean) => view.rerender(modal(open)) };
}

const closeWays: [string, () => void][] = [
  ['Esc', () => fireEvent.keyDown(titleInput(), { key: 'Escape' })],
  ['X', () => fireEvent.click(screen.getByRole('button', { name: 'Schließen' }))],
  ['Klick auf das Overlay', () => fireEvent.pointerDown(overlay())],
  ['„Abbrechen“', () => fireEvent.click(screen.getByRole('button', { name: 'Abbrechen' }))],
];

describe('BlockerModal: Rückfrage vor dem Verwerfen (D-11)', () => {
  describe.each([
    ['neu', null],
    ['bearbeiten', mockBlocker],
  ])('%s', (_mode, blocker) => {
    it.each(closeWays)('%s: geändert fragt nach', async (_name, close) => {
      const { onOpenChange } = await renderModal(blocker);
      typeTitle('Geändert');

      close();

      expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
      expect(onOpenChange).not.toHaveBeenCalled();
    });

    it.each(closeWays)('%s: unverändert schließt', async (_name, close) => {
      const { onOpenChange } = await renderModal(blocker);

      close();

      expect(onOpenChange).toHaveBeenCalledWith(false);
      expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    });
  });

  it('Speichern schließt ohne Rückfrage', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(mockCreateBlocker).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('während des Speicherns schließt nichts', async () => {
    mockCreateBlocker.mockReturnValue(new Promise(() => undefined));
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');
    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));
    await waitFor(() => expect(mockCreateBlocker).toHaveBeenCalled());

    fireEvent.keyDown(titleInput(), { key: 'Escape' });
    await tick();

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('schließt der Elternteil den Dialog, bleibt keine Rückfrage stehen', async () => {
    const { setOpen } = await renderModal();
    typeTitle('Geändert');
    fireEvent.keyDown(titleInput(), { key: 'Escape' });
    await screen.findByRole('alertdialog');

    setOpen(false);
    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    setOpen(true);
    await tick();

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });
});

function Host() {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        Öffner
      </button>
      <BlockerModal
        open={open}
        onOpenChange={setOpen}
        editBlocker={null}
        initialDate={initialDate}
        members={members}
        prefilledMemberId={mockMember.id}
        onSaved={vi.fn()}
      />
    </>
  );
}

describe('BlockerModal: Fokus rund um die Rückfrage', () => {
  async function openDirty() {
    const user = userEvent.setup();
    render(<Host />);
    const opener = screen.getByRole('button', { name: 'Öffner' });
    await user.click(opener);
    await screen.findByRole('dialog', { name: 'Neuer Blocker' });
    await user.type(titleInput(), 'Probe');
    await user.keyboard('{Escape}');
    const prompt = await screen.findByRole('alertdialog');
    return { user, opener, prompt };
  }

  it('„Abbrechen“ in der Rückfrage behält Eingabe und Fokus', async () => {
    const { user, prompt } = await openDirty();

    await user.click(within(prompt).getByRole('button', { name: 'Abbrechen' }));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    await waitFor(() => expect(titleInput()).toHaveFocus());
    expect(titleInput()).toHaveValue('Probe');
  });

  it('„Verwerfen“ schließt und gibt den Fokus an den Öffner zurück', async () => {
    const { user, opener, prompt } = await openDirty();

    await user.click(within(prompt).getByRole('button', { name: 'Verwerfen' }));

    await waitFor(() => expect(opener).toHaveFocus());
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(document.body.style.pointerEvents).not.toBe('none');
  });
});

describe('BlockerModal: Meldungen über dem Dialog (G9)', () => {
  it.each([
    ['unverändert', null],
    ['geändert', 'Geändert'],
  ])('Zeiger auf eine Meldung lässt den Dialog offen (%s)', async (_name, title) => {
    const { onOpenChange } = await renderModal();
    if (title) typeTitle(title);

    fireEvent.pointerDown(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue(title ?? '');
  });

  it('Fokus auf einer Meldung lässt den Dialog offen', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    act(() => toastButton().focus());
    fireEvent.focusIn(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });
});

// Stabile Referenzen: beide Dialoge setzen bei neuen Listen ihr Formular zurück.
const feeds: MemberFeed[] = [];
const icloudEvents: ICloudEvent[] = [
  {
    id: 1,
    uid: 'uid-1',
    etag: null,
    href: null,
    title: 'Auftritt',
    startAt: '2026-04-10T20:00:00.000Z',
    endAt: '2026-04-10T23:00:00.000Z',
    location: null,
    description: null,
    allDay: 0,
    rawIcs: null,
    lastSyncedAt: '2026-04-01T10:00:00.000Z',
    createdAt: '2026-04-01T10:00:00.000Z',
    forwardedEventId: null,
  },
];

async function renderMemberModal() {
  const onOpenChange = vi.fn();
  render(<MemberModal open onOpenChange={onOpenChange} feeds={feeds} onSaved={vi.fn()} />);
  await tick();
  return { onOpenChange };
}

async function renderForwardDialog() {
  const onOpenChange = vi.fn();
  render(
    <BatchForwardDialog
      open
      onOpenChange={onOpenChange}
      events={icloudEvents}
      onForwarded={vi.fn()}
    />,
  );
  await tick();
  return { onOpenChange };
}

describe.each([
  ['Mitglied-Dialog', renderMemberModal],
  ['Weiterleiten-Dialog', renderForwardDialog],
])('%s: Meldungen über dem Dialog (G9)', (_name, open) => {
  it('Zeiger auf eine Meldung lässt ihn offen', async () => {
    const { onOpenChange } = await open();

    fireEvent.pointerDown(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('Fokus auf einer Meldung lässt ihn offen', async () => {
    const { onOpenChange } = await open();

    act(() => toastButton().focus());
    fireEvent.focusIn(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });
});

describe('Mitglied- und Weiterleiten-Dialog: Klick daneben bleibt wie bisher', () => {
  const typeName = () =>
    fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: 'Neu' } });

  it('Mitglied geändert, Zeiger auf eine Meldung: keine Rückfrage, Eingabe bleibt', async () => {
    const { onOpenChange } = await renderMemberModal();
    typeName();

    fireEvent.pointerDown(toastButton());
    await tick();

    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.getByLabelText(/^Name/)).toHaveValue('Neu');
  });

  it('Mitglied geändert, Klick auf das Overlay: Rückfrage, „Verwerfen“ schließt', async () => {
    const { onOpenChange } = await renderMemberModal();
    typeName();

    fireEvent.pointerDown(overlay());
    const prompt = await screen.findByRole('alertdialog');
    expect(prompt).toHaveTextContent(PROMPT);
    expect(onOpenChange).not.toHaveBeenCalled();

    fireEvent.click(within(prompt).getByRole('button', { name: 'Verwerfen' }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('Weiterleiten, Klick auf das Overlay: schließt', async () => {
    const { onOpenChange } = await renderForwardDialog();

    fireEvent.pointerDown(overlay());

    expect(onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe('Weiterleiten-Dialog: Auswahl während des Ladens', () => {
  /** Der erste `listMembers`-Aufruf (Dialog) bleibt offen, der zweite (Auswahlliste) antwortet. */
  async function pickWhileLoading() {
    let resolve: (list: Member[]) => void = () => undefined;
    let reject: (err: unknown) => void = () => undefined;
    mockListMembers.mockReturnValueOnce(
      new Promise<Member[]>((res, rej) => {
        resolve = res;
        reject = rej;
      }),
    );
    await renderForwardDialog();
    const header = screen.getByRole('button', { name: /Teilnehmer/ });
    fireEvent.click(header);
    fireEvent.click(await screen.findByRole('button', { name: 'Alle Musiker' }));
    return { header, resolve, reject };
  }

  it('die späte Antwort überschreibt sie nicht', async () => {
    const { header, resolve } = await pickWhileLoading();

    await act(async () => {
      resolve([mockMember, mockMemberManager]);
      await Promise.resolve();
    });
    fireEvent.click(header);

    expect(header).toHaveTextContent('1 ausgewählt');
  });

  it('ein später Fehler leert sie nicht', async () => {
    const { header, reject } = await pickWhileLoading();

    await act(async () => {
      reject(new Error('kaputt'));
      await Promise.resolve();
    });
    fireEvent.click(header);

    expect(header).toHaveTextContent('1 ausgewählt');
  });

  it('ohne eigene Auswahl sind weiter alle Aktiven vorgewählt', async () => {
    await renderForwardDialog();

    expect(screen.getByRole('button', { name: /Teilnehmer/ })).toHaveTextContent('Alle');
  });
});

describe.each([
  ['Sperrtermin-Dialog', () => renderModal(), () => typeTitle('Geändert')],
  [
    'Mitglied-Dialog',
    renderMemberModal,
    () => fireEvent.change(screen.getByLabelText(/^Name/), { target: { value: 'Neu' } }),
  ],
])('%s: Klick auf die Fläche einer Meldung', (_name, open, change) => {
  it.each([
    ['unverändert', false],
    ['geändert', true],
  ])('bleibt offen, ohne Rückfrage (%s)', async (_state, dirty) => {
    const { onOpenChange } = await open();
    if (dirty) change();
    showToast();

    pointerDownAt(overlay(), ON_TOAST);
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('daneben fragt geändert nach', async () => {
    await open();
    change();
    showToast();

    pointerDownAt(overlay(), BESIDE_TOAST);

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
  });

  it('daneben schließt unverändert', async () => {
    const { onOpenChange } = await open();
    showToast();

    pointerDownAt(overlay(), BESIDE_TOAST);

    expect(onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe('Weiterleiten-Dialog: Klick auf die Fläche einer Meldung', () => {
  it('bleibt offen', async () => {
    const { onOpenChange } = await renderForwardDialog();
    showToast();

    pointerDownAt(overlay(), ON_TOAST);
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('daneben schließt', async () => {
    const { onOpenChange } = await renderForwardDialog();
    showToast();

    pointerDownAt(overlay(), BESIDE_TOAST);

    expect(onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe('Unsichtbare Meldungen schützen nicht', () => {
  it.each([
    ['verdeckt im Stapel', () => showToast({ 'data-visible': 'false' })],
    ['wird entfernt', () => showToast({ 'data-removed': 'true' })],
    ['ohne Breite', () => showToast({}, 0, 60)],
    ['ohne Höhe', () => showToast({}, 300, 0)],
  ])('%s', async (_name, show) => {
    const { onOpenChange } = await renderModal();
    show();

    // Ohne Ausdehnung liegt der Punkt auf der Kante, mit Ausdehnung in der Fläche.
    pointerDownAt(overlay(), { clientX: 700, clientY: 500 });

    expect(onOpenChange).toHaveBeenCalledWith(false);
  });
});

describe('BlockerModal: nach einem Speicherfehler', () => {
  it('lässt sich der Dialog wieder schließen und fragt nach', async () => {
    mockCreateBlocker.mockRejectedValue(new Error('kaputt'));
    await renderModal();
    typeTitle('Geändert');
    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));
    await screen.findByText('kaputt');

    fireEvent.keyDown(titleInput(), { key: 'Escape' });

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
  });
});

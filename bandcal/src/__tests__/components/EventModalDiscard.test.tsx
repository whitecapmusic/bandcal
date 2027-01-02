import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, fireEvent, within } from '@testing-library/react';
import { EventModal } from '@/components/events/EventModal';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus, Member } from '@/lib/api';

// D-11/G9: die Naht EventModal -> useEventForm -> Radix. Eingaben im Termin-Dialog gehen nur
// mit Zustimmung verloren, weder durch einen Schließweg noch durch einen Klick auf eine Meldung.

const mockListMembers = vi.fn();
const mockUpdateEvent = vi.fn();
const mockCancelAndDeleteEvent = vi.fn();
const mockGetEventSendStatus = vi.fn();

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@/components/events/SendDialog', () => ({ SendDialog: () => null }));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(vi.fn()) }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => Promise.resolve(mockSettings),
      listMembers: () => mockListMembers() as Promise<Member[]>,
      updateEvent: (...args: unknown[]) => mockUpdateEvent(...args) as Promise<unknown>,
      cancelAndDeleteEvent: (...args: unknown[]) =>
        mockCancelAndDeleteEvent(...args) as Promise<unknown>,
      getEventSendStatus: (...args: unknown[]) =>
        mockGetEventSendStatus(...args) as Promise<unknown>,
    },
  };
});

const INVITED: EventSendStatus = {
  last_sent_at: '2026-01-01T10:00:00.000Z',
  has_pending_update: false,
  has_sent_request: true,
  has_current_recipient: true,
  has_pending_member: false,
  method: 'REQUEST',
  recipients: [],
};

const PROMPT = 'Änderungen verwerfen?';

/** Radix hängt seinen „Klick daneben“-Listener erst in einem `setTimeout(0)` an. */
const tick = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

async function renderModal(event: BandEvent | null = mockEvent) {
  const onOpenChange = vi.fn();
  const onSaved = vi.fn();
  const modal = (open: boolean) => (
    <EventModal
      open={open}
      onOpenChange={onOpenChange}
      event={event}
      eventMemberIds={event ? [1] : undefined}
      onSaved={onSaved}
    />
  );
  const view = render(modal(true));
  await tick();
  return {
    onOpenChange,
    setOpen: (open: boolean) => view.rerender(modal(open)),
  };
}

const titleInput = () => screen.getByPlaceholderText('Titel eingeben');

function typeTitle(value: string) {
  fireEvent.change(titleInput(), { target: { value } });
}

function overlay(): Element {
  const element = document.querySelector('.bg-black\\/50');
  if (!element) throw new Error('Overlay fehlt');
  return element;
}

const closeWays: [string, () => void][] = [
  ['Esc', () => fireEvent.keyDown(titleInput(), { key: 'Escape' })],
  ['X', () => fireEvent.click(screen.getByRole('button', { name: 'Schließen' }))],
  ['Klick auf das Overlay', () => fireEvent.pointerDown(overlay())],
  ['„Abbrechen“', () => fireEvent.click(screen.getByRole('button', { name: 'Abbrechen' }))],
];

let toaster: HTMLElement;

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

beforeEach(() => {
  vi.clearAllMocks();
  mockListMembers.mockResolvedValue([mockMember]);
  mockUpdateEvent.mockResolvedValue({ kind: 'saved', sequence: 1, skippedMemberIds: [] });
  mockCancelAndDeleteEvent.mockResolvedValue({ succeeded: 1, failed: 0, skipped: 0, errors: [] });
  mockGetEventSendStatus.mockResolvedValue(INVITED);
  toaster = document.createElement('ol');
  toaster.setAttribute('data-sonner-toaster', 'true');
  toaster.innerHTML = '<li><button type="button">Rückgängig</button></li>';
  document.body.appendChild(toaster);
});

afterEach(() => {
  toaster.remove();
});

describe('EventModal: Rückfrage vor dem Verwerfen (D-11)', () => {
  it.each(closeWays)('%s: geändert fragt nach', async (_name, close) => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    close();

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it.each(closeWays)('%s: unverändert schließt', async (_name, close) => {
    const { onOpenChange } = await renderModal();

    close();

    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('Teilnehmer laden noch, Titel getippt, Esc: fragt nach', async () => {
    mockListMembers.mockReturnValue(new Promise(() => undefined));
    const { onOpenChange } = await renderModal(null);
    typeTitle('Getippt');

    fireEvent.keyDown(titleInput(), { key: 'Escape' });

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it.each([
    [
      '„Abbrechen“',
      (dialog: HTMLElement) =>
        fireEvent.click(within(dialog).getByRole('button', { name: 'Abbrechen' })),
    ],
    ['Esc', (dialog: HTMLElement) => fireEvent.keyDown(dialog, { key: 'Escape' })],
  ])('%s in der Rückfrage lässt Dialog, Eingabe und Fokus stehen', async (_name, leave) => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');
    titleInput().focus();
    fireEvent.keyDown(titleInput(), { key: 'Escape' });

    leave(await screen.findByRole('alertdialog'));

    await waitFor(() => expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument());
    await waitFor(() => expect(titleInput()).toHaveFocus());
    expect(titleInput()).toHaveValue('Geändert');
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it('„Verwerfen“ schließt und gibt die Seite wieder frei', async () => {
    const { onOpenChange, setOpen } = await renderModal();
    typeTitle('Geändert');
    fireEvent.keyDown(titleInput(), { key: 'Escape' });
    const dialog = await screen.findByRole('alertdialog');

    fireEvent.click(within(dialog).getByRole('button', { name: 'Verwerfen' }));

    expect(onOpenChange).toHaveBeenCalledTimes(1);
    expect(onOpenChange).toHaveBeenCalledWith(false);
    setOpen(false);
    await tick();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(document.body.style.pointerEvents).not.toBe('none');
  });

  it('Speichern schließt ohne Rückfrage', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(mockUpdateEvent).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('Löschen schließt ohne Rückfrage', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');
    fireEvent.click(screen.getByRole('button', { name: 'Termin löschen' }));
    const confirm = await screen.findByRole('alertdialog');

    const confirmDelete = within(confirm).getByRole('button', { name: 'Absagen und löschen' });
    await waitFor(() => expect(confirmDelete).toBeEnabled());
    fireEvent.click(confirmDelete);

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(mockCancelAndDeleteEvent).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(PROMPT)).not.toBeInTheDocument();
  });

  it('während des Speicherns schließt nichts', async () => {
    mockUpdateEvent.mockReturnValue(new Promise(() => undefined));
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');
    fireEvent.click(screen.getByRole('button', { name: 'Speichern' }));
    await waitFor(() => expect(mockUpdateEvent).toHaveBeenCalled());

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

describe('EventModal: Meldungen über dem Dialog (G9)', () => {
  const toastButton = () => {
    const button = toaster.querySelector('button');
    if (!button) throw new Error('Meldung fehlt');
    return button;
  };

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
    expect(titleInput()).toHaveValue(title ?? mockEvent.title);
  });

  it('Fokus auf einer Meldung lässt den Dialog offen', async () => {
    const { onOpenChange } = await renderModal();
    typeTitle('Geändert');

    act(() => toastButton().focus());
    fireEvent.focusIn(toastButton());
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue('Geändert');
  });
});

describe('EventModal: Klick auf die Fläche einer Meldung (G9)', () => {
  it.each([
    ['unverändert', null],
    ['geändert', 'Geändert'],
  ])('bleibt offen, ohne Rückfrage (%s)', async (_name, title) => {
    const { onOpenChange } = await renderModal();
    if (title) typeTitle(title);
    showToast();

    pointerDownAt(overlay(), ON_TOAST);
    await tick();

    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('daneben fragt geändert nach', async () => {
    await renderModal();
    typeTitle('Geändert');
    showToast();

    pointerDownAt(overlay(), BESIDE_TOAST);

    expect(await screen.findByRole('alertdialog')).toHaveTextContent(PROMPT);
  });
});

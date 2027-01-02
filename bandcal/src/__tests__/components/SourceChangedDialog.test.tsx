import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, fireEvent, within } from '@testing-library/react';
import { toast } from 'sonner';
import { EventModal } from '@/components/events/EventModal';
import { SourceChangedDialog } from '@/components/events/SourceChangedDialog';
import { mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { EventPrefill } from '@/hooks/useEventForm';
import type { CreateFromIcloudOutcome, ICloudSource } from '@/lib/api';

// D-26: die Naht EventModal -> useEventForm -> SourceChangedDialog. Hat sich der iCloud-Termin
// während des Weiterleitens geändert, entscheidet der Nutzer, welcher Stand gilt.

const mockCreate = vi.fn();

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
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
      listMembers: () => Promise.resolve([mockMember]),
      checkConflicts: () => Promise.resolve([]),
      createEventFromIcloud: (...args: unknown[]) => mockCreate(...args) as Promise<unknown>,
    },
  };
});

const SEEN: ICloudSource = {
  title: 'Stadtfest',
  startAt: '2026-06-06T20:00:00.000Z',
  endAt: '2026-06-06T23:00:00.000Z',
  location: 'Marktplatz',
  description: 'Alter Text',
  allDay: 0,
};

const CURRENT: ICloudSource = {
  ...SEEN,
  title: 'Stadtfest verlegt',
  startAt: '2026-06-07T18:00:00.000Z',
  endAt: '2026-06-07T19:30:00.000Z',
  location: 'Stadthalle',
};

const PREFILL: EventPrefill = {
  title: SEEN.title,
  startAt: SEEN.startAt,
  endAt: SEEN.endAt,
  location: 'Marktplatz',
  description: 'Alter Text',
  allDay: false,
  icloudEventId: 42,
  source: SEEN,
};

const changed = (current: ICloudSource = CURRENT): CreateFromIcloudOutcome => ({
  kind: 'sourceChanged',
  current,
});

const tick = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

const titleInput = () => screen.getByPlaceholderText('Titel eingeben');
const button = (name: string) => screen.getByRole('button', { name });
const choice = () => screen.queryByRole('alertdialog');

async function clickAndSettle(name: string) {
  fireEvent.click(button(name));
  await tick();
}

/** Öffnet das Weiterleiten, trägt eigene Angaben ein und speichert in eine Abweichung. */
async function saveIntoSourceChange(outcome = changed()) {
  mockCreate.mockResolvedValueOnce(outcome);
  const onOpenChange = vi.fn();
  const onSaved = vi.fn();
  render(<EventModal open onOpenChange={onOpenChange} onSaved={onSaved} prefill={PREFILL} />);
  await tick();
  fireEvent.click(button('Gig'));
  fireEvent.change(screen.getByLabelText(/^Manager-Notizen/), { target: { value: 'Gage offen' } });
  await clickAndSettle('Speichern');
  return { onOpenChange, onSaved };
}

beforeEach(() => {
  vi.clearAllMocks();
  mockCreate.mockReset();
  mockCreate.mockResolvedValue({ kind: 'created', id: 9, skippedMemberIds: [] });
});

describe('EventModal: geänderter iCloud-Termin beim Weiterleiten (D-26)', () => {
  it('zeigt den neuen Stand und die Wahl, ohne etwas zu melden oder zu schließen', async () => {
    const { onOpenChange, onSaved } = await saveIntoSourceChange();

    expect(choice()).toHaveTextContent('iCloud-Termin wurde geändert');
    expect(choice()).toHaveAccessibleDescription(
      /Während das Fenster offen war, hat sich der Termin in iCloud geändert\. Welcher Stand soll gelten\?/,
    );
    expect(choice()).toHaveTextContent('Stadtfest verlegt');
    expect(choice()).toHaveTextContent('Sonntag, 7. Juni 2026, 18:00 bis 19:30 Uhr');
    expect(choice()).toHaveTextContent('Stadthalle');
    expect(choice()).toHaveTextContent('Geändert: Titel, Zeit, Ort');
    for (const name of ['Zurück', 'Neuen Stand laden', 'Meinen behalten']) {
      expect(within(choice()!).getByRole('button', { name })).toBeEnabled();
    }
    expect(screen.queryByText(/leite ihn erneut weiter/)).not.toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
    expect(mockCreate).toHaveBeenCalledOnce();
  });

  it('nennt die Beschreibung, wenn nur sie anders ist', async () => {
    await saveIntoSourceChange(changed({ ...SEEN, description: 'Neuer Text' }));

    expect(within(choice()!).getByText('Geändert: Beschreibung')).toBeInTheDocument();
  });

  it('„Meinen behalten“ legt mit den Angaben des Nutzers gegen den neuen Stand an', async () => {
    const { onOpenChange, onSaved } = await saveIntoSourceChange();

    await clickAndSettle('Meinen behalten');

    expect(mockCreate).toHaveBeenCalledTimes(2);
    const [first, second] = mockCreate.mock.calls as unknown[][];
    expect(second.slice(0, -1)).toEqual(first.slice(0, -1));
    expect(second.slice(-1)).toEqual([CURRENT]);
    expect(choice()).not.toBeInTheDocument();
    expect(onSaved).toHaveBeenCalledOnce();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('„Neuen Stand laden“ füllt das Formular und speichert noch nichts', async () => {
    const { onOpenChange } = await saveIntoSourceChange();

    await clickAndSettle('Neuen Stand laden');

    expect(choice()).not.toBeInTheDocument();
    expect(mockCreate).toHaveBeenCalledOnce();
    expect(titleInput()).toHaveValue('Stadtfest verlegt');
    expect(screen.getByLabelText('Startzeit')).toHaveValue('18:00');
    expect(screen.getByLabelText('Endzeit')).toHaveValue('19:30');
    expect(screen.getByLabelText(/^Ort/)).toHaveValue('Stadthalle');
    expect(screen.getByLabelText(/^Manager-Notizen/)).toHaveValue('Gage offen');
    expect(onOpenChange).not.toHaveBeenCalled();

    // Die eigenen Angaben sind weiter ungespeichert.
    await clickAndSettle('Abbrechen');
    expect(choice()).toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalled();
  });

  it.each([
    ['„Zurück“', () => fireEvent.click(button('Zurück'))],
    ['Escape', () => fireEvent.keyDown(document.activeElement!, { key: 'Escape' })],
  ])('%s schließt nur die Rückfrage, Eingaben und Fokus bleiben', async (_, leave) => {
    const { onOpenChange } = await saveIntoSourceChange();

    leave();
    await tick();

    expect(choice()).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue('Stadtfest');
    expect(screen.getByLabelText(/^Manager-Notizen/)).toHaveValue('Gage offen');
    expect(titleInput()).toHaveFocus();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(mockCreate).toHaveBeenCalledOnce();
  });
});

describe('SourceChangedDialog', () => {
  it('sperrt die Knöpfe, solange gespeichert wird', () => {
    render(
      <SourceChangedDialog
        conflict={{ seen: SEEN, current: CURRENT }}
        busy
        onDismiss={vi.fn()}
        onLoad={vi.fn()}
        onKeep={vi.fn()}
      />,
    );

    expect(button('Neuen Stand laden')).toBeDisabled();
    expect(button('Meinen behalten')).toBeDisabled();
  });

  it('nennt ganztägig als Zeitänderung', () => {
    render(
      <SourceChangedDialog
        conflict={{ seen: SEEN, current: { ...SEEN, allDay: 1 } }}
        busy={false}
        onDismiss={vi.fn()}
        onLoad={vi.fn()}
        onKeep={vi.fn()}
      />,
    );

    expect(screen.getByText('Geändert: Zeit')).toBeInTheDocument();
  });
});

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { SettingsField } from '@/components/settings/SettingsField';

const mockUpdateSetting = vi.fn();
const mockRevealPassword = vi.fn();

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
      revealPassword: (...args: unknown[]) => mockRevealPassword(...args) as Promise<unknown>,
    },
  };
});

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({ applyLocalSettingsPatch: vi.fn() }),
}));

// D-25 (Plan 11-17): Nachladen verwirft weder eine Eingabe noch ein aufgedecktes Passwort.
describe('SettingsField: Nachladen', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockUpdateSetting.mockResolvedValue(undefined);
    mockRevealPassword.mockResolvedValue('geheim');
  });

  const password = (value: string) => (
    <SettingsField
      label="Passwort"
      settingsKey="smtp_password"
      type="password"
      value={value}
      state="set"
      revealKey="smtp_password"
      onValueChange={() => {}}
    />
  );
  const name = (value: string) => (
    <SettingsField label="Bandname" settingsKey="band_name" value={value} />
  );
  const field = (label: string) => screen.getByLabelText(label);

  it('das Auge zeigt das gespeicherte Passwort, auch nach dem Nachladen', async () => {
    const view = render(password(''));
    fireEvent.click(screen.getByRole('button', { name: 'Passwort anzeigen' }));
    await waitFor(() => expect(field('Passwort')).toHaveValue('geheim'));

    view.rerender(password('anders'));
    expect(field('Passwort')).toHaveValue('geheim');
  });

  it('eine gescheiterte Eingabe bleibt beim Nachladen stehen und wird erneut gespeichert', async () => {
    mockUpdateSetting.mockRejectedValueOnce('Datenbank gesperrt');
    const view = render(name('Alt'));
    act(() => field('Bandname').focus());
    fireEvent.change(field('Bandname'), { target: { value: 'Getippt' } });
    act(() => field('Bandname').blur());
    await screen.findByText('Datenbank gesperrt');

    view.rerender(name('Fremd'));
    expect(field('Bandname')).toHaveValue('Getippt');

    act(() => field('Bandname').focus());
    act(() => field('Bandname').blur());
    await waitFor(() => expect(mockUpdateSetting).toHaveBeenCalledTimes(2));
    expect(mockUpdateSetting).toHaveBeenLastCalledWith('band_name', 'Getippt');
  });

  // Sonst zeigte das Feld einen anderen Wert, als die Elternkomponente sendet.
  it('mit eigener save-Funktion folgt das Feld dem Wert auch im Fokus', () => {
    const field_ = (value: string) => (
      <SettingsField
        label="Host"
        settingsKey="smtp_host"
        value={value}
        onValueChange={() => {}}
        save={() => Promise.resolve(false)}
      />
    );
    const view = render(field_('alt'));
    act(() => field('Host').focus());
    fireEvent.change(field('Host'), { target: { value: 'getippt' } });
    view.rerender(field_('geladen'));
    expect(field('Host')).toHaveValue('geladen');
  });

  it('nach einem Save mit Nachladen dazwischen wird nicht erneut gespeichert', async () => {
    let finish: () => void = () => {};
    mockUpdateSetting.mockImplementationOnce(
      () => new Promise<void>((resolve) => (finish = resolve)),
    );
    const view = render(name('Alt'));
    act(() => field('Bandname').focus());
    fireEvent.change(field('Bandname'), { target: { value: 'Getippt' } });
    act(() => field('Bandname').blur());
    view.rerender(name('Fremd'));
    await act(() => Promise.resolve(finish()));

    act(() => field('Bandname').focus());
    act(() => field('Bandname').blur());
    await act(() => Promise.resolve());
    expect(mockUpdateSetting).toHaveBeenCalledTimes(1);
  });

  it('ohne ungespeicherte Eingabe erscheint der neue Wert, auch im fokussierten Feld', () => {
    const view = render(name('Alt'));
    view.rerender(name('Neu'));
    expect(field('Bandname')).toHaveValue('Neu');

    act(() => field('Bandname').focus());
    view.rerender(name('Noch neuer'));
    expect(field('Bandname')).toHaveValue('Noch neuer');
  });
});

import { useState } from 'react';
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { SettingsProvider } from '@/hooks/useSettings';
import { EmailTab } from '@/components/settings/EmailTab';
import { GeneralTab } from '@/components/settings/GeneralTab';
import { CancelDialog } from '@/components/events/CancelDialog';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus, Settings } from '@/lib/api';

// UAT G-05-2 (Phase 5, Test 2): Der Absage-Dialog zeigte nach einer Änderung in
// den Einstellungen die alte Variante, weil der globale SettingsContext nur beim
// Mount lädt. Nahttest: echter SettingsProvider, echte Settings-Tabs, echter
// CancelDialog. Der Provider wird nie neu gemountet und api.getSettings genau
// einmal gerufen; die Tabs bekommen ihren Stand hier aus einer eigenen
// Kopie, die nur aus der Fake-DB neu gesetzt wird, NICHT über den Context.

const mockGetSettings = vi.fn();
const mockUpdateSetting = vi.fn();
const mockSaveSmtpServer = vi.fn();
let fakeDb: Settings;

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: (...args: unknown[]) => mockGetSettings(...args) as Promise<unknown>,
      updateSetting: (...args: unknown[]) => mockUpdateSetting(...args) as Promise<unknown>,
      saveSmtpServer: (...args: unknown[]) => mockSaveSmtpServer(...args) as Promise<unknown>,
      getBandLogo: () => Promise.resolve(null),
    },
  };
});

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));
vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: () => Promise.resolve(() => {}),
}));
vi.mock('@/components/settings/BackupSection', () => ({ BackupSection: () => null }));
vi.mock('@/components/settings/DatabasePathSection', () => ({ DatabasePathSection: () => null }));
vi.mock('@/components/settings/FactoryResetSection', () => ({ FactoryResetSection: () => null }));

const EVENT: BandEvent = { ...mockEvent, id: 7, event_type: 'Probe', status: 'CONFIRMED' };

// Einladung ging raus, Absage-Modus (Termin nicht CANCELLED): reicht für V1a/V1b/V2.
const SENT: EventSendStatus = {
  last_sent_at: '2026-01-01T10:00:00.000Z',
  has_pending_update: false,
  has_sent_request: true,
  has_current_recipient: false,
  has_pending_member: false,
  method: 'REQUEST',
  recipients: [
    {
      member_id: 1,
      member_name: 'Anna',
      status: 'sent',
      sent_at: '2026-01-01T10:00:00.000Z',
      error: null,
    },
  ],
};

const SYNC_TEXT = /geht erst beim nächsten „Synchronisieren & E-Mails senden“/;
const NO_SYNC_TEXT = /auch nicht beim Sync/;
const V2_TEXT =
  'Der E-Mail-Versand ist nicht eingerichtet. Die Mitglieder erhalten deshalb keine Absage per E-Mail.';

/**
 * Echter Fokus (document.activeElement), nicht nur das focus-Event: SettingsField
 * setzt sein lokales Feld bei Prop-Änderungen zurück, solange der Fokus nicht im Feld liegt.
 */
function focusField(el: HTMLElement) {
  act(() => el.focus());
}

/** Nachbau von routes/Settings.tsx: lokale Kopie + refresh, der den Context NICHT anfasst. */
function RouteLike() {
  const [local, setLocal] = useState<Settings>({ ...fakeDb });
  const refresh = () => setLocal({ ...fakeDb });
  return (
    <>
      <EmailTab settings={local} refresh={refresh} />
      <GeneralTab settings={local} refresh={refresh} />
    </>
  );
}

function Harness({ dialogOpen }: { dialogOpen: boolean }) {
  return (
    <SettingsProvider>
      <RouteLike />
      <CancelDialog
        open={dialogOpen}
        onOpenChange={() => {}}
        event={EVENT}
        onCancelled={() => {}}
        sendStatus={SENT}
        eventMemberIds={[1]}
      />
    </SettingsProvider>
  );
}

describe('Nahttest: Einstellungen -> CancelDialog-Variante ohne Neustart (G-05-2)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    fakeDb = {
      ...mockSettings,
      smtp_host: 'smtp.testband.de',
      caldav_connected: 1,
      auto_send_mail_on_sync: 1,
      enabled_event_types: 'gig,probe',
    };
    mockGetSettings.mockImplementation(() => Promise.resolve({ ...fakeDb }));
    mockUpdateSetting.mockImplementation((key: string, value: string) => {
      (fakeDb as unknown as Record<string, unknown>)[key] =
        key === 'smtp_port' ? Number(value) : value;
      return Promise.resolve();
    });
    mockSaveSmtpServer.mockImplementation((host: string, port: string, encryption: string) => {
      fakeDb = {
        ...fakeDb,
        smtp_host: host,
        smtp_port: Number(port),
        smtp_encryption: encryption,
      };
      return Promise.resolve();
    });
  });

  async function mountAndWaitForProvider() {
    const view = render(<Harness dialogOpen={false} />);
    await waitFor(() => expect(mockGetSettings).toHaveBeenCalledTimes(1));
    // Context ist geladen, sobald der Dialog beim Öffnen nicht mehr "unbekannt" (VU) zeigt.
    view.rerender(<Harness dialogOpen />);
    await screen.findByText(SYNC_TEXT);
    view.rerender(<Harness dialogOpen={false} />);
    return view;
  }

  it('SMTP-Host leeren -> V2, wieder eintragen -> V1a (beide Richtungen, Provider nie neu gemountet)', async () => {
    const view = await mountAndWaitForProvider();

    const host = screen.getByLabelText('SMTP-Host');
    focusField(host);
    fireEvent.change(host, { target: { value: '' } });
    fireEvent.blur(host);
    await waitFor(() =>
      expect(mockSaveSmtpServer).toHaveBeenCalledWith('', '587', 'STARTTLS', 'host'),
    );

    view.rerender(<Harness dialogOpen />);
    expect(await screen.findByText(V2_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    view.rerender(<Harness dialogOpen={false} />);

    focusField(host);
    fireEvent.change(host, { target: { value: 'smtp.neu.de' } });
    fireEvent.blur(host);
    await waitFor(() =>
      expect(mockSaveSmtpServer).toHaveBeenCalledWith('smtp.neu.de', '587', 'STARTTLS', 'host'),
    );

    view.rerender(<Harness dialogOpen />);
    expect(await screen.findByText(SYNC_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(V2_TEXT)).not.toBeInTheDocument();

    // Öffnen und zwei Speicherungen.
    expect(mockSaveSmtpServer).toHaveBeenCalledTimes(2);
    expect(mockGetSettings).toHaveBeenCalledTimes(3);
  });

  it('Termin-Typ Probe abwählen -> V1b, wieder anhaken -> V1a (beide Richtungen, Provider einmal geladen)', async () => {
    const view = await mountAndWaitForProvider();

    fireEvent.click(screen.getByLabelText('Probe'));
    await waitFor(() =>
      expect(mockUpdateSetting).toHaveBeenCalledWith('enabled_event_types', 'gig'),
    );

    view.rerender(<Harness dialogOpen />);
    expect(await screen.findByText(NO_SYNC_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(SYNC_TEXT)).not.toBeInTheDocument();
    view.rerender(<Harness dialogOpen={false} />);

    fireEvent.click(screen.getByLabelText('Probe'));
    await waitFor(() =>
      expect(mockUpdateSetting).toHaveBeenCalledWith('enabled_event_types', 'gig,probe'),
    );

    view.rerender(<Harness dialogOpen />);
    expect(await screen.findByText(SYNC_TEXT)).toBeInTheDocument();
    expect(screen.queryByText(NO_SYNC_TEXT)).not.toBeInTheDocument();

    expect(mockGetSettings).toHaveBeenCalledTimes(1);
  });
});

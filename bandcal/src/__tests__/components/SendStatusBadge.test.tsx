import { describe, it, expect } from 'vitest';
import { render, screen } from '@testing-library/react';
import { SendStatusBadge } from '@/components/events/SendStatusBadge';
import type { EventSendStatus, RecipientStatus } from '@/lib/api';

// G-09-1 / D-24: Badge-Labels aus has_pending_update ("Termin schuldet Mail") und
// has_current_recipient ("jemand hat den aktuellen Stand"). Status kommt über die
// Prop sendStatus, kein IPC.

const SENT_AT = '2026-01-01T10:00:00.000Z';

const sentRecipient: RecipientStatus = {
  member_id: 1,
  member_name: 'Anna',
  status: 'sent',
  sent_at: SENT_AT,
  error: null,
};
const failedRecipient: RecipientStatus = {
  member_id: 2,
  member_name: 'Ben',
  status: 'failed',
  sent_at: SENT_AT,
  error: 'SMTP',
};

function status(overrides: Partial<EventSendStatus>): EventSendStatus {
  return {
    last_sent_at: SENT_AT,
    has_pending_update: false,
    recipients: [sentRecipient],
    method: 'REQUEST',
    has_sent_request: true,
    has_current_recipient: false,
    has_pending_member: false,
    ...overrides,
  };
}

function renderBadge(sendStatus: EventSendStatus) {
  return render(<SendStatusBadge eventId={1} sendStatus={sendStatus} />);
}

describe('SendStatusBadge G-09-1 / D-24', () => {
  it('offene Absage ohne aktuelles Mitglied (kein last_sent_at) -> gelb "Nicht gesendet", nie "Teilweise gesendet"', () => {
    // Zwei Fälle mit identischer Eingabe: ausgetragenes Mitglied mit offener Absage und
    // abgesagter Termin mit deaktiviertem eingeladenem Mitglied. Die Komponente kennt den
    // Terminstatus nicht; das Backend erzwingt bei CANCELLED has_current_recipient false
    // (in Rust per Fall O/P geprüft).
    renderBadge(
      status({
        last_sent_at: null,
        recipients: [],
        method: null,
        has_sent_request: true,
        has_pending_update: true,
        has_current_recipient: false,
      }),
    );
    const badge = screen.getByText('Nicht gesendet');
    expect(badge.className).toContain('bg-amber-100');
    expect(screen.queryByText(/Teilweise gesendet/)).not.toBeInTheDocument();
  });

  it('nie versendet (has_sent_request false, has_pending_update true) -> kein Badge', () => {
    const { container } = renderBadge(
      status({
        last_sent_at: null,
        recipients: [],
        method: null,
        has_sent_request: false,
        has_pending_update: true,
        has_current_recipient: false,
      }),
    );
    expect(container).toBeEmptyDOMElement();
  });

  it('Teilversand (einer gesendet, einer fehlgeschlagen, aktueller Empfänger da) -> "Teilweise gesendet (1 fehlgeschlagen)"', () => {
    renderBadge(
      status({
        recipients: [sentRecipient, failedRecipient],
        has_pending_update: true,
        has_current_recipient: true,
      }),
    );
    const badge = screen.getByText('Teilweise gesendet (1 fehlgeschlagen)');
    expect(badge.className).toContain('bg-amber-100');
    expect(screen.queryByText(/Nicht gesendet/)).not.toBeInTheDocument();
  });

  it('niemand hat den aktuellen Stand, ein Fehlschlag -> "Nicht gesendet (1 fehlgeschlagen)"', () => {
    renderBadge(
      status({
        recipients: [failedRecipient],
        has_pending_update: true,
        has_current_recipient: false,
      }),
    );
    const badge = screen.getByText('Nicht gesendet (1 fehlgeschlagen)');
    expect(badge.className).toContain('bg-amber-100');
    expect(screen.queryByText(/Teilweise gesendet/)).not.toBeInTheDocument();
  });

  it('Teilversand ohne Fehlschlag (alle Empfänger sent) -> "Teilweise gesendet" ohne Klammerzusatz', () => {
    renderBadge(
      status({
        recipients: [sentRecipient],
        has_pending_update: true,
        has_current_recipient: true,
      }),
    );
    expect(screen.getByText('Teilweise gesendet')).toBeInTheDocument();
    expect(screen.queryByText(/fehlgeschlagen/)).not.toBeInTheDocument();
  });

  it('has_current_recipient allein ändert nichts: ohne Schuld grünes "Gesendet"', () => {
    renderBadge(status({ has_pending_update: false, has_current_recipient: true }));
    const badge = screen.getByText('Gesendet');
    expect(badge.className).toContain('bg-green-100');
    expect(screen.queryByText(/Teilweise/)).not.toBeInTheDocument();
  });

  // Abgesagter Termin: das Backend erzwingt has_pending_member = false.
  it('method CANCEL ohne ausstehendes Mitglied -> "Abgesagt", auch bei has_pending_update', () => {
    renderBadge(
      status({
        method: 'CANCEL',
        has_pending_update: true,
        has_current_recipient: false,
        has_pending_member: false,
      }),
    );
    expect(screen.getByText('Abgesagt')).toBeInTheDocument();
    expect(screen.queryByText(/Nicht gesendet/)).not.toBeInTheDocument();
  });

  // Ausgetragen, per CANCEL informiert, wieder eingetragen: der Termin läuft weiter.
  it.each([
    { has_current_recipient: false, label: 'Nicht gesendet' },
    { has_current_recipient: true, label: 'Teilweise gesendet' },
  ])(
    'method CANCEL mit ausstehendem Mitglied -> "$label", nie "Abgesagt"',
    ({ has_current_recipient, label }) => {
      renderBadge(
        status({
          method: 'CANCEL',
          has_pending_update: true,
          has_current_recipient,
          has_pending_member: true,
        }),
      );
      expect(screen.getByText(label).className).toContain('bg-amber-100');
      expect(screen.queryByText(/Abgesagt/)).not.toBeInTheDocument();
    },
  );

  // D-20: abgesagter Termin, dessen Einladung komplett abgelehnt wurde. Keine Absage offen,
  // also has_pending_update false, und trotzdem hat niemand etwas bekommen.
  it('nur gescheiterte Einladungen ohne offene Mail -> "Nicht gesendet", nie grün', () => {
    renderBadge(
      status({
        recipients: [failedRecipient],
        has_sent_request: false,
        has_pending_update: false,
      }),
    );
    const badge = screen.getByText('Nicht gesendet (1 fehlgeschlagen)');
    expect(badge.className).toContain('bg-amber-100');
    expect(badge.className).not.toContain('bg-green');
    expect(screen.queryByText(/^Gesendet/)).not.toBeInTheDocument();
  });

  it('eingeladen mit späterem Fehlschlag ohne offene Mail -> grün "Gesendet (1 fehlgeschlagen)"', () => {
    renderBadge(status({ recipients: [failedRecipient], has_pending_update: false }));
    const badge = screen.getByText('Gesendet (1 fehlgeschlagen)');
    expect(badge.className).toContain('bg-green-100');
  });
});

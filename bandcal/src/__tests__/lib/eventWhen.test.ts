import { describe, it, expect } from 'vitest';
import { formatEventWhen } from '@/lib/eventWhen';

const when = (start_at: string, end_at: string, all_day = 0) =>
  formatEventWhen({ start_at, end_at, all_day });

describe('formatEventWhen (D-41)', () => {
  it('gleicher Tag mit Uhrzeit', () => {
    expect(when('2026-06-06T20:00:00.000Z', '2026-06-06T23:00:00.000Z')).toBe(
      'Samstag, 6. Juni 2026, 20:00 bis 23:00 Uhr',
    );
  });

  it('über Mitternacht', () => {
    expect(when('2026-06-06T20:00:00.000Z', '2026-06-07T02:00:00.000Z')).toBe(
      'Samstag, 6. Juni 2026, 20:00 Uhr bis Sonntag, 7. Juni 2026, 02:00 Uhr',
    );
  });

  // Das gespeicherte Ende ist inklusiv 23:59:59, es kommt kein Tag dazu.
  it('ganztägig, ein Tag', () => {
    expect(when('2026-06-06T00:00:00.000Z', '2026-06-06T23:59:59.000Z', 1)).toBe(
      'Samstag, 6. Juni 2026, ganztägig',
    );
  });

  it('ganztägig, mehrere Tage', () => {
    expect(when('2026-06-06T00:00:00.000Z', '2026-06-08T23:59:59.000Z', 1)).toBe(
      'Samstag, 6. Juni 2026 bis Montag, 8. Juni 2026, ganztägig',
    );
  });

  it('ohne Dauer', () => {
    expect(when('2026-06-06T20:00:00.000Z', '2026-06-06T20:00:00.000Z')).toBe(
      'Samstag, 6. Juni 2026, 20:00 Uhr',
    );
  });

  it.each([
    ['Beginn', 'kaputt', '2026-06-06T23:00:00.000Z'],
    ['Ende', '2026-06-06T20:00:00.000Z', 'kaputt'],
  ])('unlesbarer %s', (_name, start, end) => {
    expect(when(start, end)).toBe('Datum ungültig');
  });
});

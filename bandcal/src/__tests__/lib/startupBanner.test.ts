import { describe, it, expect } from 'vitest';
import { fallbackBannerText } from '@/lib/startupBanner';

describe('fallbackBannerText', () => {
  it('nennt für den WR-02a-Escape (database), dass die Datei nicht geöffnet werden konnte', () => {
    expect(fallbackBannerText('database')).toBe(
      'Standard-Datenbank aktiv — die Datenbank am eingestellten Speicherort konnte beim Start nicht geöffnet werden.',
    );
  });

  it('nennt für Variante B (unreachable) den bestehenden Wortlaut "nicht erreichbar"', () => {
    expect(fallbackBannerText('unreachable')).toBe(
      'Standard-Datenbank aktiv — der eingestellte Speicherort war beim Start nicht erreichbar.',
    );
  });

  it('fällt bei null auf denselben Text wie unreachable zurück (sichere Vorgabe, deckt TOCTOU ab)', () => {
    expect(fallbackBannerText(null)).toBe(fallbackBannerText('unreachable'));
  });

  it('liefert für database und unreachable NICHT denselben String (Negativkontrolle)', () => {
    expect(fallbackBannerText('database')).not.toBe(fallbackBannerText('unreachable'));
  });
});

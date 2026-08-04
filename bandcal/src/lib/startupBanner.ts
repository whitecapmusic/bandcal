import type { StartupStatus } from './api';

/**
 * WR-02: leitet den Bannertext des Fallback-Banners rein aus `fallbackReason`
 * ab -- eigene Lib-Datei statt eines Helfers direkt in `AppShell.tsx`, damit
 * sie ohne Router-/Provider-Mocks testbar ist.
 *
 * `'database'` ist der WR-02a-Escape (Variante A): der Elternordner des
 * eingestellten Speicherorts war erreichbar, die Datei selbst aber nicht
 * öffenbar/migrierbar. `'unreachable'` (Variante B) und `null` teilen sich
 * denselben, konservativeren Wortlaut -- `null` deckt u. a. den TOCTOU-Fall
 * ab, in dem der Elternordner zwischen Prüfung und tatsächlichem Zugriff
 * wieder verschwunden ist und der alte Text nach wie vor zutrifft.
 */
export function fallbackBannerText(reason: StartupStatus['fallbackReason']): string {
  if (reason === 'database') {
    return 'Standard-Datenbank aktiv — die Datenbank am eingestellten Speicherort konnte beim Start nicht geöffnet werden.';
  }
  return 'Standard-Datenbank aktiv — der eingestellte Speicherort war beim Start nicht erreichbar.';
}

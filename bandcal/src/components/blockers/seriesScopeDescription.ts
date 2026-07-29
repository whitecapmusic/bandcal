import type { BlockerSeriesScope } from '@/lib/api';

/** "1 Termin" / "N Termine" — nie "1 Termine" (Runde 4, Lücke 2). */
function termine(n: number): string {
  return n === 1 ? '1 Termin' : `${n} Termine`;
}

/**
 * D-03/C2: Description des Serien-Lösch-Dialogs.
 * scope === null  → Fallback (Umfang unbekannt, beschreibt ALLE drei Optionen,
 *                   enthält bewusst NICHT das alte Zwei-Optionen-Textfragment
 *                   der C2-Regression).
 * memberCount <= 1 → Singular-Variante (kein "1 Mitglieder", keine dritte Option).
 * memberCount > 1  → Plural-Variante (der gelockte Umfangs-Text).
 */
export function seriesScopeDescription(scope: BlockerSeriesScope | null): string {
  if (scope === null) {
    return 'Dieser Blocker gehört zu einer Wiederholungsserie. Der Umfang konnte nicht ermittelt werden. Bitte wählen Sie, ob nur dieser Termin, alle Termine dieses Mitglieds oder die Termine aller Mitglieder gelöscht werden sollen.';
  }
  if (scope.memberCount <= 1) {
    return `Dieser Blocker gehört zu einer Wiederholungsserie. Löscht ${termine(scope.thisMemberCount)} für dieses Mitglied.`;
  }
  return `Dieser Blocker gehört zu einer Wiederholungsserie. Löscht ${termine(scope.thisMemberCount)} für dieses Mitglied oder ${termine(scope.totalCount)} für ${scope.memberCount} Mitglieder.`;
}

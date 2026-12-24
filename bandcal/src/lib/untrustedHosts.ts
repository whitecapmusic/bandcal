/**
 * D-25: Hosts, die unbestätigt aus der Datenbank kamen. Sie gelten für die ganze Sitzung
 * nicht als eigene Eingabe, auch nicht nach Speichern dazwischen oder einem Reiterwechsel.
 */
export const untrustedHosts = {
  caldav: new Set<string>(),
  smtp: new Set<string>(),
};

export function resetUntrustedHosts(): void {
  untrustedHosts.caldav.clear();
  untrustedHosts.smtp.clear();
}

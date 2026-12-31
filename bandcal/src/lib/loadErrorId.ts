// Eigenes Modul statt Teil von `errors.ts` (D-23): Viele Tests ersetzen `@/lib/errors`
// durch ein Modul, das nur `showApiError` kennt. Von dort importiert, würfe jeder
// Ladefehler im `catch`.

/** Rohtext eines Fehlers, wie ihn auch `showApiError` anzeigt. */
export function errorText(err: unknown): string {
  return typeof err === 'string' ? err : String(err);
}

/** Toast-id je Fehlertext: gleiche Ladefehler ergeben eine Meldung, verschiedene bleiben. */
export function loadErrorId(err: unknown): string {
  return `load:${errorText(err)}`;
}

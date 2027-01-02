/** D-39: Das Backend hat wegen eines veralteten Stands nichts gesendet. */
export const STALE_TEXT = 'Nicht gesendet: Der Termin wurde inzwischen geändert.';
/** Wenn niemand den Sendedialog mit dem neuen Stand vorlegen kann. */
export const STALE_OPEN_AGAIN_TEXT = `${STALE_TEXT} Öffne ihn und sende ihn erneut.`;

/**
 * Text zu den Fehlern eines Versands (`SendResult.errors`): der erste, bei mehreren mit
 * der Anzahl der weiteren. Das Backend stellt möglicherweise angekommene Mails nach vorn.
 */
export function sendErrorText(errors: string[]): string {
  const [first = 'Unbekannter Fehler', ...rest] = errors;
  if (rest.length === 0) return first;
  const further = rest.length === 1 ? '1 weiterer Fehler' : `${rest.length} weitere Fehler`;
  return `${first} (und ${further})`;
}

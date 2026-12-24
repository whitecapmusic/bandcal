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

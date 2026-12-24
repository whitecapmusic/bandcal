/**
 * D-25: Was aus der Datenbank unbestätigt kam, gilt für die ganze Sitzung nicht als eigene
 * Eingabe, auch nicht nach Speichern dazwischen oder einem Reiterwechsel.
 */
type Channel = 'caldav' | 'smtp';

interface Memory {
  /** Unbestätigt geladene Hosts. */
  hosts: Set<string>;
  /** Sichtbar bestätigte Hosts. */
  freed: Set<string>;
  /** Eine geladene Adresse war nicht lesbar: Ihr Host lässt sich nicht merken. */
  unreadable: boolean;
}

const emptyMemory = (): Memory => ({ hosts: new Set(), freed: new Set(), unreadable: false });

const memory: Record<Channel, Memory> = { caldav: emptyMemory(), smtp: emptyMemory() };

/** Selbst gespeicherte Kalenderadressen; sie zählen beim Nachladen nicht als fremd. */
export const ownCaldavSaves = new Set<string>();

export function rememberUntrustedHost(channel: Channel, host: string): void {
  memory[channel].hosts.add(host);
}

export function rememberUnreadable(channel: Channel): void {
  memory[channel].unreadable = true;
}

/** Nach einer sichtbaren Bestätigung ist der Host frei. */
export function freeHost(channel: Channel, host: string): void {
  memory[channel].hosts.delete(host);
  memory[channel].freed.add(host);
}

/** Der Stand jetzt: `has` sagt, ob ein Host die sichtbare Bestätigung braucht. */
export function untrustedSnapshot(channel: Channel): { has: (host: string) => boolean } {
  const { unreadable } = memory[channel];
  const hosts = new Set(memory[channel].hosts);
  const freed = new Set(memory[channel].freed);
  return { has: (host) => hosts.has(host) || (unreadable && !freed.has(host)) };
}

export function resetUntrustedHosts(): void {
  memory.caldav = emptyMemory();
  memory.smtp = emptyMemory();
  ownCaldavSaves.clear();
}

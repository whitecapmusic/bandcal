import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  api,
  type SyncProgress,
  type SyncResult,
  type FullSyncResult,
  type FullSyncProgress,
} from '../lib/api';
import { showApiError } from '@/lib/errors';
import { flushPendingDeletes } from '@/lib/pendingDeletes';
import { beginBackendWork, markFullSyncReturned } from '@/lib/syncActivity';

interface SyncState {
  isSyncing: boolean;
  lastSyncAt: string | null; // ISO string
  caldavSyncError: string | null;
  /** SYNC-01/D-13: alleiniger Voll-Sync-Einstieg -- ersetzt die vormals getrennten
   *  Trigger-Funktionen fuer Nur-Sync und Sync-mit-Mailversand.
   *  notify=false: nur synchronisieren (Header "Nur synchronisieren", Strg+S, Sperrtermine-
   *  Button, Auto-Start). notify=true: zusaetzlich E-Mails versenden (Header-Dialog). */
  triggerFullSync: (notify: boolean) => Promise<void>;
  triggerMemberSync: (memberId: number) => Promise<void>;
  cancel: () => void;
}

const SyncContext = createContext<SyncState | null>(null);

const LS_KEY = 'bandcal-last-sync-at';

/** Hoechstzahl der Feed-Warnungen, die ein Sync-Toast auflistet. */
export const MAX_TOAST_WARNINGS = 5;

/**
 * Verbindet Warnungen mit '; ' und kappt auf `max` Eintraege; der Rest wird als
 * '; … und {k} weitere' zusammengefasst (UI-SPEC S2, Overflow).
 *
 * Warum 5: Der Toast-Stack fasst 3 Toasts mit je ~356 px Breite. Ab Phase 6
 * entsteht pro uebersprungener Serie (D-07) und pro Budget-Treffer (D-09/D-10)
 * eine Warnung; ohne Kappe flutet ein kaputter Feed den Stack. Die volle
 * Liste bleibt im Rust-Log erhalten.
 */
export function joinWarnings(list: string[], max = MAX_TOAST_WARNINGS): string {
  const shown = list.slice(0, max).join('; ');
  const remaining = list.length - max;
  return remaining > 0 ? `${shown}; … und ${remaining} weitere` : shown;
}

// C6: exportiert fuer den Pure-Test in useSyncState.test.tsx (war modul-privat).
export function formatSyncResult(result: SyncResult): { message: string; description?: string } {
  const total = result.succeeded + result.failed.length + result.skippedNoFeed;
  const message = `${result.succeeded} von ${total} Feeds erfolgreich`;
  const parts: string[] = [];

  if (result.failed.length > 0) {
    const failList = result.failed.map((f) => `${f.memberName} (${f.error})`).join(', ');
    parts.push(`Fehlgeschlagen: ${failList}`);
  }

  if (result.skippedNoFeed > 0) {
    parts.push(`${result.skippedNoFeed} Mitglieder ohne Feed-URL übersprungen`);
  }

  // B7: Feed-/RRULE-Warnungen (D-06/FEED-02) duerfen auch im Einzel-Member-
  // Sync nicht still verschwinden -- formatSyncResult ist der einzige Ort, an
  // dem triggerMemberSync seine Toast-Beschreibung baut.
  if (result.feedWarnings.length > 0) {
    parts.push(`Warnungen: ${joinWarnings(result.feedWarnings)}`);
  }

  return {
    message,
    description: parts.length > 0 ? parts.join('\n') : undefined,
  };
}

/** Erfolgs-/Warn-Toast-Zusammenfassung fuer einen vollstaendig durchgelaufenen
 *  full_sync -- nur Zaehler > 0 nennen (D-01-Stil, keine leeren "0 X"-Fragmente). */
function formatFullSyncCounters(result: FullSyncResult): string | undefined {
  const parts: string[] = [];
  if (result.feedsSucceeded > 0) parts.push(`${result.feedsSucceeded} Feeds`);
  if (result.icloudSynced > 0) parts.push(`${result.icloudSynced} iCloud-Termine`);
  const totalPushed = result.eventsPushed + result.blockersPushed;
  if (totalPushed > 0) parts.push(`${totalPushed} gepusht`);
  if (result.blockersPulled > 0) parts.push(`${result.blockersPulled} Blocker importiert`);
  const totalEmails = result.newEmailsSent + result.updateEmailsSent + result.cancelEmailsSent;
  if (totalEmails > 0) parts.push(`${totalEmails} E-Mails versendet`);
  return parts.length > 0 ? parts.join(', ') : undefined;
}

/** D-01: ein Push-Schritt-Fragment. `total` ist nur fuer den Schritt gesetzt, der
 *  innerhalb seiner Item-Schleife abgebrochen wurde -> Verhaeltnis "{n} von {total}"
 *  (auch fuer n = 0). Sonst schlichter Zaehler, nur wenn n > 0. */
function formatPushFragment(
  done: number,
  total: number | null | undefined,
  forms: { singular: string; dative: string; plural: string },
): string | undefined {
  if (total != null) {
    return `${done} von ${total} ${total === 1 ? forms.singular : forms.dative} gepusht`;
  }
  if (done > 0) {
    return `${done} ${done === 1 ? forms.singular : forms.plural} gepusht`;
  }
  return undefined;
}

/** D-03/D-01: Teil-Zusammenfassung fuer den Abbruch-/Teil-Lauf-Toast, z.B.
 *  "86 von 522 Terminen gepusht, 3 E-Mails bereits versendet" (UI-SPEC S1).
 *  Reihenfolge: Event-Push, Blocker-Push, Feeds, iCloud-Import, Mails; nur
 *  erreichte Schritte (Zaehler > 0 bzw. Nenner gesetzt) erzeugen ein Fragment. */
export function formatFullSyncPartialSummary(result: FullSyncResult): string | undefined {
  const parts: (string | undefined)[] = [
    formatPushFragment(result.eventsPushed, result.eventsPushTotal, {
      singular: 'Termin',
      dative: 'Terminen',
      plural: 'Termine',
    }),
    // D-10: Blocker werden als zusammengefasste Segmente gezaehlt.
    formatPushFragment(result.blockersPushed, result.blockersPushTotal, {
      singular: 'Sperrzeitraum',
      dative: 'Sperrzeiträumen',
      plural: 'Sperrzeiträume',
    }),
  ];
  if (result.feedsSucceeded > 0) {
    parts.push(
      result.feedsSucceeded === 1
        ? '1 Feed synchronisiert'
        : `${result.feedsSucceeded} Feeds synchronisiert`,
    );
  }
  if (result.icloudSynced > 0) {
    parts.push(
      result.icloudSynced === 1
        ? '1 iCloud-Termin importiert'
        : `${result.icloudSynced} iCloud-Termine importiert`,
    );
  }
  const totalEmails = result.newEmailsSent + result.updateEmailsSent + result.cancelEmailsSent;
  if (totalEmails > 0) {
    parts.push(
      totalEmails === 1 ? '1 E-Mail bereits versendet' : `${totalEmails} E-Mails bereits versendet`,
    );
  }
  const present = parts.filter((p): p is string => p !== undefined);
  return present.length > 0 ? present.join(', ') : undefined;
}

/** D-09: alle nicht-fatalen Teilfehler-Klassen fuer den Warn-Toast-Description-Text. */
function collectFullSyncPartialErrors(result: FullSyncResult): string[] {
  const lines: string[] = [];
  if (result.feedsFailed.length > 0) {
    lines.push(
      `Feeds: ${result.feedsFailed.map((f) => `${f.memberName} (${f.error})`).join(', ')}`,
    );
  }
  if (result.icloudErrors.length > 0) {
    lines.push(`iCloud: ${result.icloudErrors.join('; ')}`);
  }
  if (result.syncErrors.length > 0) {
    lines.push(`Sync: ${result.syncErrors.join('; ')}`);
  }
  if (result.emailErrors.length > 0) {
    lines.push(`E-Mail: ${result.emailErrors.join('; ')}`);
  }
  if (result.icloudSyncWarning) {
    lines.push(result.icloudSyncWarning);
  }
  return lines;
}

/** B6/B8: nicht-fatale Feed-/iCloud-Warnungen (RRULE-Skip, 365-Cap,
 *  Blocker-Pull-Skip) -- getrennt von collectFullSyncPartialErrors, weil diese
 *  Warnungen AUCH im Erfolgs-Pfad (success===true) angezeigt werden muessen.
 *  Ohne diesen Helper wuerde der bisherige toast.success-Zweig sie still
 *  verschlucken (D-06: nie stiller Drop). */
export function collectFullSyncWarnings(result: FullSyncResult): string[] {
  const lines: string[] = [];
  if (result.feedWarnings.length > 0) {
    lines.push(`Feed-Warnungen: ${joinWarnings(result.feedWarnings)}`);
  }
  if (result.icloudWarnings.length > 0) {
    lines.push(`iCloud-Warnungen: ${result.icloudWarnings.join('; ')}`);
  }
  return lines;
}

/** W-2: Text der Absage-Meldung. Eine lange Liste rollt für sich, der Hinweis
 *  darunter bleibt sichtbar. */
function cancelledDescription(cancelled: string[]): React.ReactNode {
  const intro = 'In iCloud nicht mehr gefunden: ';
  const list = `${joinWarnings(cancelled, cancelled.length)}.`;
  const hint =
    'Hast du einen Termin nur in einen anderen Kalender verschoben, lege ihn in BandCal neu an.';
  if (cancelled.length <= MAX_TOAST_WARNINGS) return `${intro}${list} ${hint}`;
  return (
    <>
      {intro}
      {/* Ohne stopPropagation begänne sonner beim Ziehen am Rollbalken eine
          Wischgeste und schlösse die Meldung. */}
      <div
        // Die Liste muss auch per Tastatur rollbar sein.
        // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
        tabIndex={0}
        className="max-h-[40vh] overflow-y-auto"
        onPointerDown={(e) => e.stopPropagation()}
      >
        {list}
      </div>
      {hint}
    </>
  );
}

/** W-2: eigene Meldungen neben dem `sync`-Toast, in jedem Ergebnispfad und
 *  auch beim stillen Autostart -- eine Absage ist endgültig. */
function showCancelNotices(result: FullSyncResult): void {
  if (result.icloudCancelSkipped.length > 0) {
    // Feste id: der Zustand wiederholt sich.
    toast.warning('Termine nicht abgesagt', {
      id: 'icloud-cancel-skipped',
      description: `Sie fehlen im Abruf aus iCloud, in BandCal bleiben sie unverändert: ${joinWarnings(result.icloudCancelSkipped)}. Hast du einen davon in iCloud verschoben, passe ihn in BandCal an.`,
      duration: Infinity,
    });
  }
  const cancelled = result.icloudAutoCancelled;
  if (cancelled.length > 0) {
    // Zuletzt, damit die endgültige Absage im Stapel obenauf liegt. Ohne id,
    // damit ein späterer Lauf sie nicht ersetzt; ungekürzt, weil im Log nur IDs stehen.
    toast.warning('In BandCal abgesagt', {
      description: cancelledDescription(cancelled),
      duration: Infinity,
    });
  }
}

/** B3/D-08: caldavSyncError wird aus den Result-Daten abgeleitet statt aus einer
 *  geworfenen Exception -- muss in JEDEM Ergebnispfad laufen (Setzen bei Fehlern,
 *  Leeren bei Erfolg), sonst stirbt das Import-Tab-Badge nach der full_sync-
 *  Migration dauerhaft, weil sie ihren einzigen bisherigen Producer verliert. */
function deriveCaldavSyncError(result: FullSyncResult): string | null {
  if (result.fatalError) return result.fatalError;
  if (result.icloudErrors.length > 0) return result.icloudErrors.join('; ');
  return null;
}

export function SyncProvider({ children }: { children: React.ReactNode }) {
  const [isSyncing, setIsSyncing] = useState(false);
  // FE-H03: synchronous concurrency guard. `isSyncing` state is async/batched,
  // so a rapid double-click can let two calls both observe isSyncing === false.
  // The ref is read+written synchronously, so the second call returns early.
  const isSyncingRef = useRef(false);
  // D-04: „Abbrechen“ vor dem Sync-Aufruf. `cancel_sync` allein genügt nicht,
  // weil `full_sync` das Flag beim Start zurücksetzt (`try_begin_cancellable`).
  const cancelRequestedRef = useRef(false);
  const [lastSyncAt, setLastSyncAt] = useState<string | null>(() => {
    try {
      return localStorage.getItem(LS_KEY);
    } catch {
      return null;
    }
  });

  // CalDAV sync error state (for badge in Import tab, per locked decision)
  const [caldavSyncError, setCaldavSyncError] = useState<string | null>(null);

  // Track whether auto-sync on mount has already been triggered
  const autoSyncFired = useRef(false);

  function persistLastSync(iso: string) {
    setLastSyncAt(iso);
    try {
      localStorage.setItem(LS_KEY, iso);
    } catch {
      // ignore
    }
  }

  /** true: Der Nutzer hat in diesem Lauf abgebrochen, der Sync-Aufruf unterbleibt. */
  function stopIfCancelled(): boolean {
    if (!cancelRequestedRef.current) return false;
    toast.info('Sync abgebrochen', { id: 'sync', duration: 6000 });
    return true;
  }

  // SYNC-01/D-13: alleiniger Voll-Sync-Kern. `silent` unterdrueckt NUR den
  // fatalError-Toast (D-08: CalDAV-Startfehler beim App-Start erzeugen keinen
  // Toast, nur das Badge) -- der Cancel-Toast und der Teilfehler-Warn-Toast
  // feuern unveraendert, weil sie schon heute (Feed-/Push-Teilfehler,
  // Nutzer-Klick auf "Abbrechen") sowohl am Start als auch manuell sichtbar sind.
  const runFullSync = useCallback(async (notify: boolean, silent: boolean): Promise<void> => {
    if (isSyncingRef.current) return;
    isSyncingRef.current = true;
    cancelRequestedRef.current = false;
    setIsSyncing(true);
    const releaseBackendWork = beginBackendWork();
    toast.loading(
      notify ? 'Synchronisierung und E-Mail-Versand...' : 'Feeds werden synchronisiert...',
      { id: 'sync' },
    );
    try {
      // D-04: Ausstehende Löschungen zuerst, sonst sieht der Sync (und der
      // Mailversand) einen Termin, den der Nutzer schon gelöscht hat.
      const { failed, unreadable } = await flushPendingDeletes();
      if (stopIfCancelled()) return;
      // D-36: Nach einer gescheiterten Löschung geht keine E-Mail raus. Ohne Versand
      // läuft der Sync weiter, auch der Autostart.
      if (notify && failed + unreadable > 0) {
        toast.error(
          'Nicht synchronisiert: Ein gelöschter Termin konnte nicht entfernt werden. Es wurde keine E-Mail verschickt.',
          { id: 'sync', duration: Infinity },
        );
        return;
      }

      // D-06/UI-SPEC S5: einmaliger Hinweis, solange der Re-Push nach dem Update
      // aussteht (Backend-Flag `repush_pending`, erst von einem vollstaendigen
      // full_sync-Push geloescht). Auch am stillen Auto-Start sichtbar (`silent`
      // unterdrueckt nur den fatalError-Toast). Schlaegt die Abfrage fehl, laeuft
      // der Sync ohne Hinweis und ohne Fehler-Toast weiter. Der isSyncingRef-Guard
      // oben verhindert einen zweiten parallelen Lauf (StrictMode-Doppeleffekt),
      // der Hinweis erscheint also hoechstens einmal pro Lauf.
      const repushPending = await api.getCaldavRepushPending().catch(() => false);
      if (repushPending) {
        toast.info('Einmaliger vollständiger Abgleich mit iCloud', {
          id: 'hash-migration',
          description:
            'Nach dem Update werden alle Termine und Sperrtermine einmal neu zu iCloud übertragen. Dieser Sync dauert deshalb länger als gewöhnlich.',
          duration: 10000,
        });
      }

      // Zwischen dieser Prüfung und api.fullSync darf kein await stehen.
      if (stopIfCancelled()) return;
      let result: FullSyncResult;
      try {
        result = await api.fullSync(notify);
      } catch (err) {
        markFullSyncReturned(false);
        throw err;
      }
      markFullSyncReturned(true);

      // B3: caldavSyncError-Ableitung aus Result-Daten -- laeuft in JEDEM Pfad
      // (Setzen bei Fehlern, Leeren bei Erfolg), bevor die vier Ergebnispfade
      // unten ueberhaupt verzweigen.
      setCaldavSyncError(deriveCaldavSyncError(result));
      showCancelNotices(result);

      if (result.cancelled) {
        console.info('[BandCal] full_sync abgebrochen durch Benutzer');
        if (result.emailErrors.length > 0) {
          // SEC-13 / D-23: auch ein Abbruch verschluckt keine gescheiterten Mails.
          toast.warning('Sync abgebrochen', {
            id: 'sync',
            description: [
              formatFullSyncPartialSummary(result),
              `E-Mail: ${result.emailErrors.join('; ')}`,
            ]
              .filter((s): s is string => !!s)
              .join('\n'),
            duration: Infinity,
          });
        } else {
          toast.info('Sync abgebrochen', {
            id: 'sync',
            description: formatFullSyncPartialSummary(result),
            duration: 6000,
          });
        }
        return; // D-04: kein persistLastSync bei Abbruch
      }

      if (result.fatalError) {
        // D-10: sichtbarer Teil-Lauf-Hinweis -- benennt, was lief (Zaehler)
        // und was nicht (fatalError-Text). D-08: am Auto-Start unterdrueckt.
        // G-08-3/D-06: die Warnungen (z. B. "Löschung in iCloud steht aus") stehen
        // auch im Offline-/Fehlerfall im Toast -- nie stiller Drop.
        if (!silent) {
          toast.error('Sync unvollständig', {
            id: 'sync',
            description: [
              [result.fatalError, formatFullSyncPartialSummary(result)]
                .filter((s): s is string => !!s)
                .join(' — '),
              ...collectFullSyncWarnings(result),
            ].join('\n'),
            duration: Infinity,
          });
        } else {
          // O-1/D-08: stiller Start -- den oben geoeffneten Lade-Toast schliessen,
          // sonst bleibt der Spinner ohne Fehler-Toast stehen.
          toast.dismiss('sync');
        }
        return; // D-12: kein persistLastSync
      }

      if (!result.success) {
        // D-09/D-12: nicht-fatale Teilfehler (Feeds/iCloud/Sync/E-Mail) --
        // Mail-Phase lief ggf. trotzdem durch, aber "Letzter Sync" wird NICHT
        // gesetzt (D-12: zero errors of any kind). Warnungen (B8) erscheinen
        // im selben Description-Text mit.
        toast.warning(formatFullSyncCounters(result) ?? 'Sync teilweise fehlgeschlagen', {
          id: 'sync',
          description: [
            ...collectFullSyncPartialErrors(result),
            ...collectFullSyncWarnings(result),
          ].join('\n'),
          duration: 10000,
        });
        return;
      }

      // result.success === true -- einzige verbleibende persistLastSync-
      // Aufrufstelle im Voll-Sync-Pfad (D-04/D-12). B6: nicht-fatale Feed-/
      // iCloud-Warnungen duerfen den Erfolgs-Toast nicht still uebergehen --
      // persistLastSync laeuft in BEIDEN Zweigen unveraendert (Warnungen sind
      // keine Fehler).
      const warnings = collectFullSyncWarnings(result);
      if (warnings.length > 0) {
        toast.warning(formatFullSyncCounters(result) ?? 'Sync abgeschlossen', {
          id: 'sync',
          description: warnings.join('\n'),
          duration: 10000,
        });
      } else {
        toast.success(formatFullSyncCounters(result) ?? 'Sync abgeschlossen', {
          id: 'sync',
          duration: 5000,
        });
      }
      persistLastSync(new Date().toISOString());
    } catch (err) {
      // z.B. D-11-Guard-Kollision ("Es läuft bereits ein Sync — bitte warten
      // oder abbrechen") oder ein sonstiger invoke-Fehler.
      const msg = typeof err === 'string' ? `Sync fehlgeschlagen: ${err}` : 'Sync fehlgeschlagen';
      toast.error(msg, { id: 'sync', duration: Infinity });
    } finally {
      releaseBackendWork();
      setIsSyncing(false);
      isSyncingRef.current = false;
    }
  }, []);

  const triggerFullSync = useCallback(
    (notify: boolean): Promise<void> => runFullSync(notify, false),
    [runFullSync],
  );

  const triggerMemberSync = useCallback(async (memberId: number): Promise<void> => {
    if (isSyncingRef.current) return;
    isSyncingRef.current = true;
    cancelRequestedRef.current = false;
    setIsSyncing(true);
    const releaseBackendWork = beginBackendWork();
    toast.loading('Feeds werden synchronisiert...', { id: 'sync' });
    try {
      await flushPendingDeletes();
      // Zugleich die Prüfung unmittelbar vor dem Aufruf: kein await dazwischen.
      if (stopIfCancelled()) return;
      const result: SyncResult = await api.syncSingleMemberFeed(memberId);
      const { message, description } = formatSyncResult(result);
      const hasErrors = result.failed.length > 0;
      if (hasErrors) {
        toast.error(message, {
          id: 'sync',
          description,
          duration: Infinity,
        });
      } else if (result.feedWarnings.length > 0) {
        // B7: keine Fehler, aber nicht-fatale Feed-Warnungen (RRULE-Skip,
        // 365-Cap) -- formatSyncResult verschluckt sie nicht mehr.
        toast.warning(message, {
          id: 'sync',
          description,
          duration: 10000,
        });
      } else {
        toast.success(message, {
          id: 'sync',
          description,
          duration: 5000,
        });
      }
      persistLastSync(new Date().toISOString());
    } catch (err) {
      const msg =
        typeof err === 'string' ? `Feed-Sync fehlgeschlagen: ${err}` : 'Feed-Sync fehlgeschlagen';
      toast.error(msg, { id: 'sync', duration: Infinity });
    } finally {
      releaseBackendWork();
      setIsSyncing(false);
      isSyncingRef.current = false;
    }
  }, []);

  const cancel = useCallback((): void => {
    cancelRequestedRef.current = true;
    api.cancelSync().catch((err) => showApiError(err, 'Sync konnte nicht abgebrochen werden'));
    toast.info('Sync wird abgebrochen...', { id: 'sync', duration: 3000 });
  }, []);

  // Tauri event listener for live sync progress updates. Zwei getrennte Listener
  // (RESEARCH.md Anti-Pattern: Payload-Formen nicht vermischen):
  // (1) sync_progress -- Feed-Zaehler-Format, liefert waehrend der full_sync-
  //     Feed-Phase und beim Einzel-Member-Sync die Per-Feed-Zaehler (D-01).
  // (2) full_sync_progress -- NEU (SYNC-06, Plan 02-02): Phasen-Label + optionale
  //     done/total-Zaehler, inkl. der W1-Push-Zaehler der iCloud-Phase
  //     ("Events werden gepusht... 5/50").
  // Beide Handler teilen sich zwei Haertungen (SYNC-08/AUD-050):
  // - isSyncingRef.current-Gate als erste Zeile: kein Progress-Toast ausserhalb
  //   eines laufenden Syncs, damit ein verspaetetes Event nicht den Final-/
  //   Abbruch-Toast ueberschreibt.
  // - StrictMode-sicheres Cleanup ueber ein Effect-lokales `cancelled`-Flag:
  //   resolved ein listen()-Promise erst NACH dem Unmount (Double-Invoke-Fall),
  //   wird die unlisten-Funktion sofort aufgerufen statt in der lokalen Liste zu
  //   landen -- kein verwaister Listener.
  useEffect(() => {
    let cancelled = false;
    const unlistenFns: UnlistenFn[] = [];

    listen<SyncProgress>('sync_progress', (event) => {
      if (!isSyncingRef.current) return;
      const { done, total, memberName } = event.payload;
      toast.loading(`${done}/${total} Feeds synchronisiert... (${memberName})`, { id: 'sync' });
    })
      .then((fn) => {
        if (cancelled) {
          fn();
          return;
        }
        unlistenFns.push(fn);
      })
      .catch(console.error);

    listen<FullSyncProgress>('full_sync_progress', (event) => {
      if (!isSyncingRef.current) return;
      const { label, done, total } = event.payload;
      const counters = done != null && total != null ? ` ${done}/${total}` : '';
      toast.loading(`${label}${counters}`, { id: 'sync' });
    })
      .then((fn) => {
        if (cancelled) {
          fn();
          return;
        }
        unlistenFns.push(fn);
      })
      .catch(console.error);

    return () => {
      cancelled = true;
      unlistenFns.forEach((fn) => fn());
    };
  }, []);

  // Auto-sync on app start (once). D-07: immer notify=false (nie Mailversand
  // ungefragt); D-08: silent=true unterdrueckt nur den fatalError-Toast.
  useEffect(() => {
    if (autoSyncFired.current) return;
    autoSyncFired.current = true;
    void runFullSync(false, true);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const contextValue = useMemo(
    () => ({
      isSyncing,
      lastSyncAt,
      caldavSyncError,
      triggerFullSync,
      triggerMemberSync,
      cancel,
    }),
    [isSyncing, lastSyncAt, caldavSyncError, triggerFullSync, triggerMemberSync, cancel],
  );

  return <SyncContext.Provider value={contextValue}>{children}</SyncContext.Provider>;
}

export function useSyncState(): SyncState {
  const ctx = useContext(SyncContext);
  if (!ctx) {
    throw new Error('useSyncState must be used inside SyncProvider');
  }
  return ctx;
}

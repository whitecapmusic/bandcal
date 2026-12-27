import { useState } from 'react';
import { Plus, X, Loader2, CheckCircle, AlertCircle, RefreshCw, TriangleAlert } from 'lucide-react';
import { openUrl } from '@tauri-apps/plugin-opener';
import { formatDistanceToNow } from 'date-fns';
import { de } from 'date-fns/locale';
import { AlertDialog } from 'radix-ui';
import { api, type MemberFeed, type FeedValidationResult } from '@/lib/api';
import { parseLocalISO } from '@/lib/dates';
import { useSyncState } from '@/hooks/useSyncState';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

interface FeedChipListProps {
  memberId: number | null;
  feeds: MemberFeed[];
  onFeedsChanged: () => void;
}

export function FeedChipList({ memberId, feeds, onFeedsChanged }: FeedChipListProps) {
  const [showAddSection, setShowAddSection] = useState(false);
  const [newUrl, setNewUrl] = useState('');
  const [newLabel, setNewLabel] = useState('');
  const [validating, setValidating] = useState(false);
  const [validationResult, setValidationResult] = useState<FeedValidationResult | null>(null);
  const [validationError, setValidationError] = useState<string | null>(null);
  const [toggling, setToggling] = useState<number | null>(null);
  const [deleting, setDeleting] = useState<number | null>(null);
  // FEED-09: Bestaetigung vor destruktivem Feed-Loeschen (statt Sofort-Delete).
  const [deleteConfirmFeed, setDeleteConfirmFeed] = useState<MemberFeed | null>(null);
  const [adding, setAdding] = useState(false);
  const [addError, setAddError] = useState<string | null>(null);
  const [updatingFilter, setUpdatingFilter] = useState<number | null>(null);

  const { isSyncing, triggerMemberSync } = useSyncState();

  if (memberId === null) {
    return (
      <div className="space-y-2">
        <p className="text-sm text-muted-foreground italic">
          Zuerst Mitglied speichern, dann Feeds hinzufügen
        </p>
      </div>
    );
  }

  async function handleValidate() {
    if (!newUrl.trim()) return;
    setValidating(true);
    setValidationResult(null);
    setValidationError(null);
    try {
      const result = await api.validateFeed(newUrl.trim());
      setValidationResult(result);
      // Update URL field if webcal was converted
      if (result.converted) {
        setNewUrl(result.url);
      }
    } catch (err) {
      setValidationError(typeof err === 'string' ? err : 'Validierung fehlgeschlagen');
    } finally {
      setValidating(false);
    }
  }

  async function handleAdd() {
    if (!validationResult || !memberId) return;
    setAdding(true);
    setAddError(null);
    try {
      await api.addMemberFeed(memberId, validationResult.url, newLabel.trim());
      onFeedsChanged();
      setShowAddSection(false);
      setNewUrl('');
      setNewLabel('');
      setValidationResult(null);
      setValidationError(null);
    } catch (err) {
      setAddError(typeof err === 'string' ? err : 'Feed konnte nicht gespeichert werden');
      showApiError(err, 'Feed konnte nicht gespeichert werden');
    } finally {
      setAdding(false);
    }
  }

  async function handleToggle(feed: MemberFeed) {
    setToggling(feed.id);
    try {
      await api.toggleMemberFeed(feed.id, feed.enabled === 0);
      onFeedsChanged();
    } catch (err) {
      showApiError(err, 'Feed konnte nicht umgeschaltet werden');
    } finally {
      setToggling(null);
    }
  }

  async function handleDelete(feedId: number) {
    setDeleting(feedId);
    try {
      await api.deleteMemberFeed(feedId);
      onFeedsChanged();
    } catch (err) {
      showApiError(err, 'Feed konnte nicht gelöscht werden');
    } finally {
      setDeleting(null);
    }
  }

  async function handleFilterModeChange(feedId: number, mode: 'all_day' | 'all') {
    setUpdatingFilter(feedId);
    try {
      await api.updateMemberFeedFilter(feedId, mode);
      onFeedsChanged();
    } catch (err) {
      showApiError(err, 'Feed-Filter konnte nicht aktualisiert werden');
    } finally {
      setUpdatingFilter(null);
    }
  }

  // C-WR-01: der Sync schreibt last_error / empty_kept_blockers in member_feeds.
  // Danach die Feed-Liste neu laden (auch wenn der Sync mit Fehler endete),
  // sonst zeigt das offene Modal veraltete Chips und einen veralteten S1-Hinweis.
  async function handleMemberSync(id: number) {
    try {
      await triggerMemberSync(id);
    } finally {
      onFeedsChanged();
    }
  }

  function handleCancelAdd() {
    setShowAddSection(false);
    setNewUrl('');
    setNewLabel('');
    setValidationResult(null);
    setValidationError(null);
    setAddError(null);
  }

  return (
    <div className="space-y-3">
      {/* Per-member sync button */}
      {feeds.length > 0 && (
        <div className="flex items-center justify-between">
          <span className="text-xs text-muted-foreground font-medium">Feeds</span>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => void handleMemberSync(memberId)}
            disabled={isSyncing}
            className="h-6 px-2 text-xs text-muted-foreground hover:text-foreground"
            title="Feeds dieses Mitglieds synchronisieren"
          >
            <RefreshCw size={12} className={cn('mr-1', isSyncing && 'animate-spin')} />
            Sync
          </Button>
        </div>
      )}

      {/* Existing feeds */}
      {feeds.length > 0 && (
        <div className="space-y-2">
          {feeds.map((feed) => (
            <div key={feed.id} className="space-y-1">
              <div
                className={cn(
                  'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-xs',
                  feed.enabled
                    ? feed.last_error
                      ? 'bg-red-500/10 border-red-500/30 text-red-400'
                      : 'bg-green-500/10 border-green-500/30 text-green-400'
                    : 'bg-muted border-border text-muted-foreground',
                )}
              >
                {/* Toggle button */}
                <button
                  type="button"
                  onClick={() => handleToggle(feed)}
                  disabled={toggling === feed.id}
                  className="hover:opacity-70 transition-opacity"
                  title={feed.enabled ? 'Deaktivieren' : 'Aktivieren'}
                  aria-label={`${feed.enabled ? 'Deaktivieren' : 'Aktivieren'}: ${feed.label || feed.url}`}
                >
                  {toggling === feed.id ? (
                    <Loader2 size={12} className="animate-spin" />
                  ) : feed.enabled ? (
                    feed.last_error ? (
                      <AlertCircle size={12} />
                    ) : (
                      <CheckCircle size={12} />
                    )
                  ) : (
                    <RefreshCw size={12} />
                  )}
                </button>

                {/* Feed label */}
                <span className="max-w-32 truncate" title={feed.url}>
                  {feed.label || feed.url}
                </span>

                {/* Event count */}
                {feed.event_count !== null && feed.enabled === 1 && (
                  <span className="opacity-60">({feed.event_count})</span>
                )}

                {/* Delete button -- oeffnet FEED-09-Bestaetigung statt Sofort-Delete */}
                <button
                  type="button"
                  onClick={() => setDeleteConfirmFeed(feed)}
                  disabled={deleting === feed.id}
                  className="hover:opacity-70 transition-opacity ml-0.5"
                  title="Feed entfernen"
                  aria-label={`Feed entfernen: ${feed.label || feed.url}`}
                >
                  {deleting === feed.id ? (
                    <Loader2 size={12} className="animate-spin" />
                  ) : (
                    <X size={12} />
                  )}
                </button>
              </div>

              {/* Feed metadata row: last_synced_at + filter_mode */}
              <div className="flex items-center gap-3 pl-1">
                {feed.last_synced_at && (
                  <span className="text-xs text-muted-foreground">
                    Zuletzt: {/* [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen. */}
                    {(() => {
                      try {
                        return formatDistanceToNow(parseLocalISO(feed.last_synced_at), {
                          addSuffix: true,
                          locale: de,
                        });
                      } catch {
                        return 'Datum ungültig';
                      }
                    })()}
                  </span>
                )}
                {feed.last_error && (
                  <span className="text-xs text-red-400 truncate max-w-48" title={feed.last_error}>
                    Fehler: {feed.last_error}
                  </span>
                )}
                <div className="flex items-center gap-1">
                  {updatingFilter === feed.id && (
                    <Loader2 size={10} className="animate-spin text-muted-foreground" />
                  )}
                  <Select
                    value={feed.filter_mode}
                    onValueChange={(val) =>
                      handleFilterModeChange(feed.id, val as 'all_day' | 'all')
                    }
                    disabled={updatingFilter === feed.id}
                  >
                    <SelectTrigger size="sm" className="h-5 text-xs px-1.5 py-0 min-w-[120px]">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="all_day">Nur ganztägig</SelectItem>
                      <SelectItem value="all">Alle Events</SelectItem>
                    </SelectContent>
                  </Select>
                </div>
              </div>

              {/* AVL-08 / UI-SPEC S1: persistenter Hinweis, wenn der Feed zuletzt leer war und
                  Sperrtermine stehen blieben. Nur Text + Icon (nie Fuellung/Pill), kein Button (D-13). */}
              {feed.enabled === 1 &&
                feed.empty_kept_blockers != null &&
                feed.empty_kept_blockers > 0 && (
                  <TooltipProvider>
                    <Tooltip>
                      <TooltipTrigger asChild>
                        <div
                          // Tooltip-Trigger muss per Tastatur erreichbar sein (UI-SPEC S1, D-12)
                          // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex
                          tabIndex={0}
                          className="flex items-start gap-1 pl-1 text-xs text-amber-700 dark:text-amber-300 cursor-help"
                        >
                          <span className="flex h-4 shrink-0 items-center">
                            <TriangleAlert size={12} aria-hidden="true" />
                          </span>
                          {feed.empty_kept_blockers === 1
                            ? 'Feed lieferte zuletzt keine Termine – 1 älterer Sperrtermin bleibt vorerst bestehen.'
                            : `Feed lieferte zuletzt keine Termine – ${feed.empty_kept_blockers} ältere Sperrtermine bleiben vorerst bestehen.`}
                        </div>
                      </TooltipTrigger>
                      <TooltipContent className="max-w-xs">
                        Die älteren Sperrtermine bleiben erhalten, weil ein leerer Feed auch ein
                        Fehler des Kalenderanbieters sein kann. Sobald der Feed wieder Termine
                        liefert, verschwindet dieser Hinweis von selbst. Um die alten Sperrtermine
                        jetzt zu entfernen: Feed entfernen und neu hinzufügen.
                      </TooltipContent>
                    </Tooltip>
                  </TooltipProvider>
                )}
            </div>
          ))}
        </div>
      )}

      {/* Add button (hidden when max 5 reached) */}
      {feeds.length < 5 && !showAddSection && (
        <button
          type="button"
          onClick={() => setShowAddSection(true)}
          className="inline-flex items-center gap-1 text-xs text-primary hover:text-primary/80 font-medium transition-colors"
        >
          <Plus size={14} />
          Feed hinzufügen
        </button>
      )}

      {/* Add section */}
      {showAddSection && (
        <div className="space-y-2 rounded-md border border-border p-3 bg-muted/30">
          <div className="space-y-1.5">
            <label htmlFor="feed-url-input" className="text-xs font-medium text-foreground">
              Feed-URL
            </label>
            <div className="flex gap-2">
              <Input
                id="feed-url-input"
                value={newUrl}
                onChange={(e) => {
                  setNewUrl(e.target.value);
                  setValidationResult(null);
                  setValidationError(null);
                }}
                placeholder="https://calendar.google.com/... oder webcal://..."
                className="text-sm h-8"
              />
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={handleValidate}
                disabled={!newUrl.trim() || validating}
                className="shrink-0"
              >
                {validating ? <Loader2 size={14} className="animate-spin mr-1" /> : null}
                Validieren
              </Button>
            </div>
          </div>

          {/* Validation feedback */}
          {validationResult && (
            <div className="space-y-1">
              <p className="text-xs text-green-400 flex items-center gap-1">
                <CheckCircle size={12} />
                {validationResult.event_count} Events gefunden
              </p>
              {validationResult.converted && (
                <p className="text-xs text-muted-foreground">
                  webcal:// wurde zu https:// konvertiert
                </p>
              )}
            </div>
          )}
          {validationError && (
            <p className="text-xs text-red-400 flex items-center gap-1">
              <AlertCircle size={12} />
              {validationError}
            </p>
          )}

          <div className="space-y-1.5">
            <label htmlFor="feed-label-input" className="text-xs font-medium text-foreground">
              Bezeichnung (optional)
            </label>
            <Input
              id="feed-label-input"
              value={newLabel}
              onChange={(e) => setNewLabel(e.target.value)}
              placeholder="z.B. Google Kalender privat"
              className="text-sm h-8"
            />
          </div>

          {addError && (
            <p className="text-xs text-red-400 flex items-center gap-1">
              <AlertCircle size={12} />
              {addError}
            </p>
          )}

          <div className="flex gap-2 pt-1">
            <Button
              type="button"
              size="sm"
              onClick={handleAdd}
              disabled={!validationResult || adding}
            >
              {adding ? <Loader2 size={14} className="animate-spin mr-1" /> : null}
              Hinzufügen
            </Button>
            <Button type="button" variant="outline" size="sm" onClick={handleCancelAdd}>
              Abbrechen
            </Button>
          </div>
        </div>
      )}

      {/* Help text */}
      <div className="space-y-1 text-xs text-muted-foreground leading-relaxed">
        <p className="font-medium text-foreground/70">So findest du die ICS-URL:</p>
        <ul className="list-disc list-inside space-y-0.5 pl-1">
          <li>
            <span className="font-medium">Google Calendar:</span> Einstellungen → Kalender auswählen
            → &quot;Geheime Adresse im iCal-Format&quot; kopieren
          </li>
          <li>
            <span className="font-medium">Apple iCloud:</span> Kalender teilen → Öffentlicher
            Kalender → webcal:// Link kopieren (wird automatisch konvertiert)
          </li>
          <li>
            <span className="font-medium">Outlook:</span> Einstellungen → Geteilte Kalender →
            ICS-Link veröffentlichen
          </li>
        </ul>
        <p>
          <button
            type="button"
            onClick={() =>
              openUrl('https://www.onecal.io/de/blog/how-to-get-an-ics-url-for-your-calendar')
            }
            className="text-primary hover:underline"
          >
            Ausführliche Anleitung für alle Kalender-Anbieter →
          </button>
        </p>
      </div>

      {/* FEED-09: Loesch-Bestaetigung */}
      <AlertDialog.Root
        open={deleteConfirmFeed !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteConfirmFeed(null);
        }}
      >
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[100] bg-black/50" />
          <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[100] -translate-x-1/2 -translate-y-1/2 w-[420px] rounded-lg border border-border bg-card p-6 shadow-xl">
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Feed löschen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              Feed &quot;{deleteConfirmFeed?.label || deleteConfirmFeed?.url}&quot; inkl.
              importierter Sperrtermine entfernen?
            </AlertDialog.Description>
            <div className="flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                >
                  Abbrechen
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={() => {
                    if (deleteConfirmFeed) void handleDelete(deleteConfirmFeed.id);
                    setDeleteConfirmFeed(null);
                  }}
                  className="px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm font-medium hover:bg-destructive/90 transition-colors"
                >
                  Entfernen
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </div>
  );
}

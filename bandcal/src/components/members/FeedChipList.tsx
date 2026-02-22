import { useState } from 'react';
import { Plus, X, Loader2, CheckCircle, AlertCircle, RefreshCw } from 'lucide-react';
import { api, type MemberFeed, type FeedValidationResult } from '@/lib/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';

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
  const [adding, setAdding] = useState(false);
  const [addError, setAddError] = useState<string | null>(null);

  if (memberId === null) {
    return (
      <div className="space-y-2">
        <p className="text-sm text-muted-foreground italic">
          Zuerst Mitglied speichern, dann Feeds hinzufugen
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
      console.error('addMemberFeed error:', err);
    } finally {
      setAdding(false);
    }
  }

  async function handleToggle(feed: MemberFeed) {
    setToggling(feed.id);
    try {
      await api.toggleMemberFeed(feed.id, feed.enabled === 0);
      onFeedsChanged();
    } finally {
      setToggling(null);
    }
  }

  async function handleDelete(feedId: number) {
    setDeleting(feedId);
    try {
      await api.deleteMemberFeed(feedId);
      onFeedsChanged();
    } finally {
      setDeleting(null);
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
      {/* Existing feeds */}
      {feeds.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {feeds.map((feed) => (
            <div
              key={feed.id}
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

              {/* Delete button */}
              <button
                type="button"
                onClick={() => handleDelete(feed.id)}
                disabled={deleting === feed.id}
                className="hover:opacity-70 transition-opacity ml-0.5"
                title="Feed entfernen"
              >
                {deleting === feed.id ? (
                  <Loader2 size={12} className="animate-spin" />
                ) : (
                  <X size={12} />
                )}
              </button>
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
          Feed hinzufugen
        </button>
      )}

      {/* Add section */}
      {showAddSection && (
        <div className="space-y-2 rounded-md border border-border p-3 bg-muted/30">
          <div className="space-y-1.5">
            <label className="text-xs font-medium text-foreground">Feed-URL</label>
            <div className="flex gap-2">
              <Input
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
            <label className="text-xs font-medium text-foreground">Bezeichnung (optional)</label>
            <Input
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
              Hinzufugen
            </Button>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={handleCancelAdd}
            >
              Abbrechen
            </Button>
          </div>
        </div>
      )}

      {/* Help text */}
      <div className="space-y-1 text-xs text-muted-foreground leading-relaxed">
        <p className="font-medium text-foreground/70">So findest du die ICS-URL:</p>
        <ul className="list-disc list-inside space-y-0.5 pl-1">
          <li><span className="font-medium">Google Calendar:</span> Einstellungen → Kalender auswählen → &quot;Geheime Adresse im iCal-Format&quot; kopieren</li>
          <li><span className="font-medium">Apple iCloud:</span> Kalender teilen → Öffentlicher Kalender → webcal:// Link kopieren (wird automatisch konvertiert)</li>
          <li><span className="font-medium">Outlook:</span> Einstellungen → Geteilte Kalender → ICS-Link veröffentlichen</li>
        </ul>
        <p>
          <a
            href="https://www.onecal.io/de/blog/how-to-get-an-ics-url-for-your-calendar"
            target="_blank"
            rel="noopener noreferrer"
            className="text-primary hover:underline"
          >
            Ausführliche Anleitung für alle Kalender-Anbieter →
          </a>
        </p>
      </div>
    </div>
  );
}

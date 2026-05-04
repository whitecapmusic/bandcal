import { useEffect } from 'react';
import { X, Pencil } from 'lucide-react';
import { RoleBadge } from './RoleBadge';
import { type Member, type MemberFeed, parseTags } from '@/lib/api';
import { cn } from '@/lib/utils';
import { parseLocalISO } from '@/lib/dates';

interface MemberDetailPanelProps {
  member: Member | null;
  feeds: MemberFeed[];
  onClose: () => void;
  onEdit: () => void;
}

export function MemberDetailPanel({ member, feeds, onClose, onEdit }: MemberDetailPanelProps) {
  // Close on Escape key
  useEffect(() => {
    if (!member) return;
    function handleKey(e: KeyboardEvent) {
      if (e.key === 'Escape') onClose();
    }
    document.addEventListener('keydown', handleKey);
    return () => document.removeEventListener('keydown', handleKey);
  }, [member, onClose]);

  if (!member) return null;

  const tags = parseTags(member.tags);
  const isActive = member.active === 1;
  const enabledFeeds = feeds.filter((f) => f.enabled === 1);

  return (
    <>
      {/* Backdrop */}
      <div className="fixed inset-0 z-30" onClick={onClose} aria-hidden="true" />

      {/* Panel */}
      <div
        className={cn(
          'fixed right-0 top-0 bottom-0 z-40 w-96 bg-card border-l border-border shadow-2xl',
          'flex flex-col',
          'translate-x-0 transition-transform duration-200',
        )}
        role="complementary"
        aria-label="Mitglied-Details"
      >
        {/* Header */}
        <div className="flex items-start justify-between px-5 pt-5 pb-4 border-b border-border">
          <div className="flex-1 min-w-0">
            <h2 className="text-base font-semibold truncate">{member.name}</h2>
            <div className="flex items-center gap-2 mt-1.5">
              <RoleBadge role={member.role} />
              <span
                className={cn(
                  'text-xs px-1.5 py-0.5 rounded-full border',
                  isActive
                    ? 'text-green-400 border-green-500/30 bg-green-500/10'
                    : 'text-muted-foreground border-border bg-muted',
                )}
              >
                {isActive ? 'Aktiv' : 'Inaktiv'}
              </span>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            className="p-1.5 rounded-md hover:bg-muted transition-colors text-muted-foreground shrink-0 ml-2"
            aria-label="Panel schliessen"
          >
            <X size={16} />
          </button>
        </div>

        {/* Scrollable content */}
        <div className="flex-1 overflow-y-auto px-5 py-4 space-y-5">
          {/* Kontakt section */}
          <section className="space-y-3">
            <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
              Kontakt
            </h3>
            <div className="space-y-2 text-sm">
              <div>
                <span className="text-muted-foreground text-xs block mb-0.5">E-Mail</span>
                <a href={`mailto:${member.email}`} className="text-primary hover:underline">
                  {member.email}
                </a>
              </div>
              {member.instrument && (
                <div>
                  <span className="text-muted-foreground text-xs block mb-0.5">Instrument</span>
                  <span>{member.instrument}</span>
                </div>
              )}
            </div>
          </section>

          {/* Tags section */}
          {tags.length > 0 && (
            <section className="space-y-3">
              <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                Tags
              </h3>
              <div className="flex flex-wrap gap-1.5">
                {tags.map((tag) => (
                  <span
                    key={tag}
                    className="inline-flex items-center text-xs px-2 py-0.5 rounded-full bg-secondary text-secondary-foreground"
                  >
                    {tag}
                  </span>
                ))}
              </div>
            </section>
          )}

          {/* Kalender-Feeds section */}
          <section className="space-y-3">
            <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
              Kalender-Feeds
            </h3>
            {feeds.length === 0 ? (
              <p className="text-sm text-muted-foreground">Keine Feeds konfiguriert</p>
            ) : (
              <div className="space-y-2">
                {feeds.map((feed) => (
                  <div
                    key={feed.id}
                    className="rounded-md border border-border bg-muted/30 p-3 text-sm space-y-1"
                  >
                    <div className="flex items-start justify-between gap-2">
                      <span className="font-medium truncate flex-1" title={feed.url}>
                        {feed.label || feed.url}
                      </span>
                      <span
                        className={cn(
                          'text-xs px-1.5 py-0.5 rounded-full border shrink-0',
                          feed.enabled
                            ? 'text-green-400 border-green-500/30 bg-green-500/10'
                            : 'text-muted-foreground border-border bg-muted',
                        )}
                      >
                        {feed.enabled ? 'Aktiv' : 'Inaktiv'}
                      </span>
                    </div>
                    <div className="flex items-center gap-3 text-xs text-muted-foreground">
                      {feed.event_count !== null && <span>{feed.event_count} Events</span>}
                      {feed.last_synced_at && (
                        <span>
                          {/* [FE-BUG-04 / D-10] Render-Pfad: Fallback statt White-Screen. */}
                          Sync:{' '}
                          {(() => {
                            try {
                              return parseLocalISO(feed.last_synced_at!).toLocaleDateString(
                                'de-DE',
                              );
                            } catch {
                              return 'Datum ungültig';
                            }
                          })()}
                        </span>
                      )}
                    </div>
                    {feed.last_error && <p className="text-xs text-red-400">{feed.last_error}</p>}
                  </div>
                ))}
                <p className="text-xs text-muted-foreground">
                  {enabledFeeds.length} von {feeds.length} Feeds aktiv
                </p>
              </div>
            )}
          </section>
        </div>

        {/* Footer */}
        <div className="px-5 py-4 border-t border-border">
          <button
            type="button"
            onClick={onEdit}
            className="w-full flex items-center justify-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
          >
            <Pencil size={14} />
            Bearbeiten
          </button>
        </div>
      </div>
    </>
  );
}

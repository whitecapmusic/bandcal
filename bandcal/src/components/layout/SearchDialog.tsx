/**
 * Strg+F: Suche über Termine und Sperrtermine (UX-12, D-26, D-27). Combobox-Muster:
 * Der Fokus bleibt im Suchfeld, die Pfeiltasten markieren den Treffer.
 */
import { useEffect, useMemo, useRef, useState, type KeyboardEvent, type RefObject } from 'react';
import { useNavigate } from 'react-router';
import { X } from 'lucide-react';
import { Dialog } from 'radix-ui';
import { LoadError } from '@/components/LoadError';
import { Input } from '@/components/ui/input';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { api, type BandEvent, type Blocker, type Member } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { setJumpTarget } from '@/lib/jumpTarget';
import { loadErrorId } from '@/lib/loadErrorId';
import { useEventHidden } from '@/lib/pendingDeletes';
import { searchEntries, type SearchHit } from '@/lib/searchEntries';
import { keepOpenForToast } from '@/lib/toastOutside';
import { cn } from '@/lib/utils';

interface SearchData {
  events: BandEvent[];
  blockers: Blocker[];
  members: Member[];
  now: Date;
}

const LIST_ID = 'search-hits';
const hitKey = (hit: SearchHit) => `${hit.kind}-${hit.id}`;
const optionId = (key: string) => `search-option-${key}`;

interface SearchPanelProps {
  open: boolean;
  inputRef: RefObject<HTMLInputElement | null>;
  onPick: (hit: SearchHit) => void;
}

/**
 * Jedes Öffnen beginnt frisch. Wird während der Schließ-Animation erneut geöffnet,
 * bleibt die Komponente gemountet und setzt ihren Zustand selbst zurück.
 */
function SearchPanel({ open, inputRef, onPick }: SearchPanelProps) {
  const isEventHidden = useEventHidden();
  const [data, setData] = useState<SearchData | 'loading' | 'failed'>('loading');
  const [attempt, setAttempt] = useState(0);
  const [query, setQuery] = useState('');
  const [activeKey, setActiveKey] = useState<string | null>(null);
  const [wasOpen, setWasOpen] = useState(open);
  const [reopened, setReopened] = useState(0);

  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setReopened((n) => n + 1);
      setData('loading');
      setQuery('');
      setActiveKey(null);
    }
  }

  // Beim ersten Öffnen setzt `onOpenAutoFocus` den Fokus, danach läuft es nicht mehr.
  useEffect(() => {
    if (reopened > 0) inputRef.current?.focus();
  }, [reopened, inputRef]);

  useEffect(() => {
    let alive = true;
    Promise.all([api.listEvents(), api.listBlockers(undefined, true), api.listMembers()])
      .then(([events, blockers, members]) => {
        if (alive) setData({ events, blockers, members, now: new Date() });
      })
      .catch((err: unknown) => {
        if (!alive) return;
        setData('failed');
        showApiError(err, 'Die Suche konnte nicht geladen werden', { id: loadErrorId(err) });
      });
    return () => {
      alive = false;
    };
  }, [attempt, reopened]);

  const ready = typeof data === 'object' ? data : null;
  const { hits, total } = useMemo(() => {
    if (!ready) return { hits: [], total: 0 };
    // D-07: ausgeblendete Termine dürfen nicht auftauchen.
    const events = ready.events.filter((e) => !isEventHidden(e));
    return searchEntries({ ...ready, events, query });
  }, [ready, isEventHidden, query]);

  const activeIndex = Math.max(
    0,
    hits.findIndex((hit) => hitKey(hit) === activeKey),
  );
  const active: SearchHit | undefined = hits[activeIndex];
  const activeId = active && optionId(hitKey(active));

  useEffect(() => {
    // jsdom kennt scrollIntoView nicht.
    if (activeId && 'scrollIntoView' in Element.prototype) {
      document.getElementById(activeId)?.scrollIntoView({ block: 'nearest' });
    }
  }, [activeId]);

  let status = '';
  if (data === 'loading') status = 'Wird geladen';
  else if (ready && query.trim()) {
    if (total === 0) status = `Nichts gefunden für „${query.trim()}“`;
    else if (total > hits.length) {
      status = `${hits.length} von ${total} Treffern, gib mehr ein, um einzugrenzen`;
    } else status = `${total} Treffer`;
  }

  function handleKeyDown(e: KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const step = e.key === 'ArrowDown' ? 1 : -1;
      const next = Math.min(Math.max(activeIndex + step, 0), hits.length - 1);
      if (active) setActiveKey(hitKey(hits[next]));
    } else if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
      e.preventDefault();
      if (active) onPick(active);
    }
  }

  return (
    <>
      <div className="px-6 py-4">
        <Input
          ref={inputRef}
          role="combobox"
          aria-label="Suchbegriff"
          aria-controls={LIST_ID}
          aria-expanded={hits.length > 0}
          aria-autocomplete="list"
          aria-activedescendant={activeId}
          autoComplete="off"
          spellCheck={false}
          placeholder="Titel, Ort, Mitglied oder Datum"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setActiveKey(null);
          }}
          onKeyDown={handleKeyDown}
        />
        <p aria-live="polite" className="mt-2 min-h-4 text-xs text-muted-foreground">
          {status}
        </p>
      </div>

      {data === 'failed' && (
        <LoadError
          message="Die Suche konnte nicht geladen werden."
          onRetry={() => {
            // Der Knopf verschwindet, der Fokus gehört zurück ins Feld.
            inputRef.current?.focus();
            setData('loading');
            setAttempt((n) => n + 1);
          }}
        />
      )}

      <ul
        id={LIST_ID}
        role="listbox"
        aria-label="Treffer"
        className="min-h-0 overflow-y-auto px-3 pb-3"
      >
        {hits.map((hit) => {
          const key = hitKey(hit);
          return (
            // Tastatur: Pfeile und Enter im Suchfeld (Combobox-Muster).
            // eslint-disable-next-line jsx-a11y/click-events-have-key-events
            <li
              key={key}
              id={optionId(key)}
              role="option"
              aria-selected={hit === active}
              // Der Fokus bleibt im Suchfeld.
              onMouseDown={(e) => e.preventDefault()}
              onMouseMove={() => setActiveKey(key)}
              onClick={() => onPick(hit)}
              className={cn('cursor-pointer rounded-md px-3 py-2', hit === active && 'bg-muted')}
            >
              <div className="text-sm font-medium break-words">{hit.title}</div>
              <div
                className={cn(
                  'text-xs break-words',
                  hit === active ? 'text-foreground' : 'text-muted-foreground',
                )}
              >
                {hit.subtitle}
                {hit.isPast && ' · vergangen'}
              </div>
            </li>
          );
        })}
      </ul>
    </>
  );
}

interface SearchDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function SearchDialog({ open, onOpenChange }: SearchDialogProps) {
  const navigate = useNavigate();
  const returnFocus = useReturnFocus();
  const inputRef = useRef<HTMLInputElement>(null);
  const picked = useRef<SearchHit | null>(null);

  // Ein Treffer aus dem vorigen Öffnen verfällt: Wird während der Schließ-Animation
  // erneut geöffnet, lief `onCloseAutoFocus` nie.
  useEffect(() => {
    if (open) picked.current = null;
  }, [open]);

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
        <Dialog.Content
          aria-describedby={undefined}
          onInteractOutside={keepOpenForToast}
          onOpenAutoFocus={(e) => {
            returnFocus.onOpenAutoFocus();
            e.preventDefault();
            inputRef.current?.focus();
          }}
          onCloseAutoFocus={(e) => {
            const hit = picked.current;
            if (!hit) {
              returnFocus.onCloseAutoFocus(e);
              return;
            }
            // Erst jetzt ist die Fokusfalle abgebaut. Früher gesetzt, nähme die
            // schließende Suche der Zielzeile den Fokus wieder weg.
            picked.current = null;
            e.preventDefault();
            void navigate(hit.kind === 'event' ? '/events' : '/blockers');
            setJumpTarget({ kind: hit.kind, id: hit.id });
          }}
          className={cn(
            'fixed left-1/2 top-[12vh] z-50 -translate-x-1/2',
            'flex w-[520px] max-h-[76vh] flex-col',
            'rounded-lg border border-border bg-card shadow-xl',
            'data-[state=open]:animate-in data-[state=closed]:animate-out',
            'data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0',
            'data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
          )}
        >
          <div className="flex items-center justify-between px-6 pt-6 pb-4 border-b border-border">
            <Dialog.Title className="text-lg font-semibold">
              Termine und Sperrtermine suchen
            </Dialog.Title>
            <Dialog.Close asChild>
              <button
                type="button"
                className="p-1.5 rounded-md hover:bg-muted transition-colors text-muted-foreground"
                aria-label="Schließen"
              >
                <X size={16} />
              </button>
            </Dialog.Close>
          </div>
          <SearchPanel
            open={open}
            inputRef={inputRef}
            onPick={(hit) => {
              picked.current = hit;
              onOpenChange(false);
            }}
          />
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

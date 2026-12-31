import { useState, useEffect, useMemo, useCallback, useRef } from 'react';
import { Search, Plus } from 'lucide-react';
import { toast } from 'sonner';
import { api, type Member, type MemberFeed } from '@/lib/api';
import { MembersTable } from '@/components/members/MembersTable';
import { MemberModal } from '@/components/members/MemberModal';
import { MemberDetailPanel } from '@/components/members/MemberDetailPanel';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import { reloadKeepingFocus, useReloadAfterSync } from '@/hooks/useReloadAfterSync';
import { LoadError } from '@/components/LoadError';
import { EmptyState } from '@/components/EmptyState';
import { ListSkeleton } from '@/components/ListSkeleton';

type RoleFilter = 'Alle' | 'Manager' | 'Musiker' | 'Crew';
type SortCol = 'name' | 'role' | 'instrument' | 'email';
type SortDir = 'asc' | 'desc';

const ROLE_FILTERS: RoleFilter[] = ['Alle', 'Manager', 'Musiker', 'Crew'];

export default function Members() {
  const [members, setMembers] = useState<Member[]>([]);
  const [feedsByMember, setFeedsByMember] = useState<Record<number, MemberFeed[]>>({});
  const [search, setSearch] = useState('');
  const [roleFilter, setRoleFilter] = useState<RoleFilter>('Alle');
  const [sortCol, setSortCol] = useState<SortCol>('name');
  const [sortDir, setSortDir] = useState<SortDir>('asc');

  // Modal state
  const [modalOpen, setModalOpen] = useState(false);
  const [editingMember, setEditingMember] = useState<Member | undefined>(undefined);

  // Detail panel state
  const [selectedMember, setSelectedMember] = useState<Member | null>(null);

  // Fokus-Ziel, wenn der eigentliche Öffner oder alle Zeilen weg sind (D-22).
  const addButtonRef = useRef<HTMLButtonElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  // Nur die neueste Antwort schreibt in den State.
  const loadSeqRef = useRef(0);
  const [loadFailed, setLoadFailed] = useState(false);
  // Bis zum ersten Erfolg ist „leer“ nicht bekannt, so lange steht das Skelett (D-19).
  const [hasLoaded, setHasLoaded] = useState(false);
  const hasLoadedRef = useRef(false);
  // Ein gefüllter Stand bleibt bei Fehlern stehen, dann genügt der Toast. Ein leerer
  // Stand zeigt stattdessen den Ladefehler (D-22).
  const loadedCountRef = useRef(0);

  const loadMembers = useCallback(async (): Promise<Member[]> => {
    const myId = ++loadSeqRef.current;
    try {
      const list = await api.listMembers();
      if (myId === loadSeqRef.current) {
        hasLoadedRef.current = true;
        loadedCountRef.current = list.length;
        setHasLoaded(true);
        setLoadFailed(false);
        setMembers(list);
      }

      // Load feeds for all members in parallel
      const feedsMap: Record<number, MemberFeed[]> = {};
      const failed: number[] = [];
      await Promise.all(
        list.map(async (m) => {
          try {
            feedsMap[m.id] = await api.listMemberFeeds(m.id);
          } catch (err) {
            // Ohne Namen: Gleiche Fehler fallen zu einer Meldung zusammen (D-23).
            showApiError(err, 'Feeds konnten nicht geladen werden', { id: loadErrorId(err) });
            failed.push(m.id);
          }
        }),
      );
      if (myId === loadSeqRef.current) {
        // Ein gescheiterter Feed-Load lässt den vorherigen Stand des Mitglieds stehen.
        setFeedsByMember((prev) => {
          for (const id of failed) feedsMap[id] = prev[id] ?? [];
          return feedsMap;
        });
      }
      // Return the fresh list so callers can derive authoritative state from it.
      return list;
    } catch (err) {
      const nothingToShow = !hasLoadedRef.current || loadedCountRef.current === 0;
      if (myId === loadSeqRef.current && nothingToShow) setLoadFailed(true);
      showApiError(err, 'Mitglieder konnten nicht geladen werden', { id: loadErrorId(err) });
      // Callers always receive an array. Return [] on failure (not the current
      // `members` state) to keep loadMembers' identity stable — otherwise it would
      // re-trigger the useEffect that depends on it.
      return [];
    }
  }, []);

  useEffect(() => {
    void loadMembers();
  }, [loadMembers]);

  // C-WR-01: ein Sync (Header, Auto-Sync beim Start, Einzel-Sync) schreibt
  // last_error / empty_kept_blockers in member_feeds, danach neu laden.
  useReloadAfterSync(loadMembers, () => addButtonRef.current);

  // Client-side filter + sort
  const filtered = useMemo(() => {
    let list = members;
    if (roleFilter !== 'Alle') list = list.filter((m) => m.role === roleFilter);
    if (search) {
      const q = search.toLowerCase();
      list = list.filter(
        (m) => m.name.toLowerCase().includes(q) || m.email.toLowerCase().includes(q),
      );
    }
    return [...list].sort((a, b) => {
      // LOW-020: SortCol is constrained to string-valued Member fields
      // ('name' | 'role' | 'instrument' | 'email'). If a future column is
      // added here that isn't a string, the `localeCompare` calls below
      // would silently coerce — keep this union tight or add a type guard
      // before reaching this point.
      const va = a[sortCol] ?? '';
      const vb = b[sortCol] ?? '';
      return sortDir === 'asc' ? va.localeCompare(vb) : vb.localeCompare(va);
    });
  }, [members, search, roleFilter, sortCol, sortDir]);

  function handleSort(col: SortCol) {
    if (sortCol === col) {
      setSortDir((d) => (d === 'asc' ? 'desc' : 'asc'));
    } else {
      setSortCol(col);
      setSortDir('asc');
    }
  }

  function handleEdit(member: Member) {
    setEditingMember(member);
    setModalOpen(true);
  }

  function handleAddNew() {
    setEditingMember(undefined);
    setModalOpen(true);
  }

  // „Erstes Mitglied anlegen“ verschwindet mit dem ersten Mitglied. Darum ist schon beim
  // Öffnen „Mitglied hinzufügen“ das Ziel, an das der Dialog den Fokus zurückgibt.
  function handleAddFirst() {
    addButtonRef.current?.focus();
    handleAddNew();
  }

  async function handleToggleActive(member: Member) {
    try {
      await api.toggleMemberActive(member.id, member.active === 0);
      const updatedList = await loadMembers();
      // Update selected member if it's the same one — derive from the freshly
      // loaded list (authoritative server state) rather than a stale closure value.
      if (selectedMember?.id === member.id) {
        setSelectedMember(updatedList.find((m) => m.id === member.id) ?? null);
      }
    } catch (err) {
      showApiError(err, 'Mitglied konnte nicht aktualisiert werden');
    }
  }

  async function handleDelete(member: Member) {
    try {
      await api.deleteMember(member.id);
      toast.success(`${member.name} wurde gelöscht`);
      // Clear selection if deleted member was selected
      if (selectedMember?.id === member.id) {
        setSelectedMember(null);
      }
      await loadMembers();
    } catch (err) {
      // WR-02: Die Löschsperre nennt den Ausweg (Austragen, Update/Absage senden)
      // und muss ohne „Details anzeigen“ lesbar sein, deshalb direkt in den Toast.
      toast.error('Mitglied konnte nicht gelöscht werden', {
        description: typeof err === 'string' ? err : String(err),
        duration: 15000,
      });
    }
  }

  function handleRowClick(member: Member) {
    setSelectedMember((prev) => (prev?.id === member.id ? null : member));
  }

  function handleRoleFilter(role: string) {
    setRoleFilter(role as RoleFilter);
  }

  function handleResetFilters() {
    setSearch('');
    setRoleFilter('Alle');
    // Der Knopf verschwindet mit der leeren Zeile.
    searchRef.current?.focus();
  }

  function handleModalOpenChange(open: boolean) {
    setModalOpen(open);
    if (!open) {
      setEditingMember(undefined);
      // Reload members+feeds whenever the modal closes so the detail panel
      // always reflects feed changes made inside the modal (add/delete/toggle).
      void loadMembers();
    }
  }

  function handleSaved() {
    // Intentionally a no-op: MemberModal.handleSave always calls onOpenChange(false)
    // after onSaved(), so handleModalOpenChange drives the single authoritative reload.
    // Reloading here too would cause TWO loadMembers round-trips per save (FE-H10a).
  }

  return (
    <div className="flex flex-col h-full p-6 gap-4">
      {/* Page header */}
      <div className="flex items-center justify-between">
        <h1 className="text-2xl font-bold">Mitglieder</h1>
        <button
          ref={addButtonRef}
          type="button"
          onClick={handleAddNew}
          className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
        >
          <Plus size={16} />
          Mitglied hinzufügen
        </button>
      </div>

      {/* Search + role filter bar */}
      <div className="flex items-center gap-3 flex-wrap">
        {/* Search input */}
        <div className="relative flex-1 min-w-48 max-w-sm">
          <Search
            size={15}
            className="absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none"
          />
          <input
            ref={searchRef}
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Suchen..."
            className="w-full h-9 pl-9 pr-3 rounded-md border border-input bg-transparent text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px]"
          />
        </div>

        {/* Role filter chips */}
        <div className="flex items-center gap-1.5">
          {ROLE_FILTERS.map((rf) => (
            <button
              key={rf}
              type="button"
              onClick={() => setRoleFilter(rf)}
              className={cn(
                'px-3 py-1.5 rounded-full text-xs font-medium border transition-colors',
                roleFilter === rf
                  ? 'bg-primary text-primary-foreground border-primary'
                  : 'border-border text-muted-foreground hover:border-muted-foreground/50 hover:text-foreground',
              )}
            >
              {rf}
            </button>
          ))}
        </div>
      </div>

      {/* Members table */}
      {loadFailed ? (
        <LoadError
          message="Mitglieder konnten nicht geladen werden."
          onRetry={() => void reloadKeepingFocus(loadMembers, () => addButtonRef.current)}
        />
      ) : !hasLoaded ? (
        <ListSkeleton label="Mitglieder werden geladen" />
      ) : members.length === 0 ? (
        <EmptyState
          title="Noch keine Mitglieder"
          actionLabel="Erstes Mitglied anlegen"
          onAction={handleAddFirst}
        />
      ) : (
        <MembersTable
          members={filtered}
          feedsByMember={feedsByMember}
          sortCol={sortCol}
          sortDir={sortDir}
          onSort={handleSort}
          onEdit={handleEdit}
          onToggleActive={handleToggleActive}
          onDelete={handleDelete}
          onNoRowLeft={() => addButtonRef.current?.focus()}
          onRowClick={handleRowClick}
          onRoleFilter={handleRoleFilter}
          onResetFilters={handleResetFilters}
        />
      )}

      {/* Add/Edit modal */}
      <MemberModal
        open={modalOpen}
        onOpenChange={handleModalOpenChange}
        member={editingMember}
        feeds={editingMember ? (feedsByMember[editingMember.id] ?? []) : []}
        onSaved={handleSaved}
        returnFocusFallback={() => addButtonRef.current}
      />

      {/* Detail panel */}
      <MemberDetailPanel
        member={selectedMember}
        feeds={selectedMember ? (feedsByMember[selectedMember.id] ?? []) : []}
        onClose={() => setSelectedMember(null)}
        onEdit={() => {
          if (selectedMember) {
            handleEdit(selectedMember);
            setSelectedMember(null);
          }
        }}
      />
    </div>
  );
}

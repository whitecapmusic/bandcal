import { useState, useEffect } from 'react';
import { TriangleAlert } from 'lucide-react';
import { api, type Member, type ConflictInfo, parseTags } from '@/lib/api';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';

const ROLE_COLORS: Record<string, string> = {
  Musiker: '#8B5CF6',
  Crew: '#6B7280',
  Manager: '#3B82F6',
};

const ROLE_ORDER: Array<'Musiker' | 'Crew' | 'Manager'> = ['Musiker', 'Crew', 'Manager'];

interface RecipientPickerProps {
  selectedIds: number[];
  onChange: (ids: number[]) => void;
  editMode?: boolean;
  originalIds?: number[];
  /** Live conflict data from useConflicts — per-member warning icons are shown when a member has a conflict */
  conflicts?: ConflictInfo[];
}

export function RecipientPicker({
  selectedIds,
  onChange,
  editMode,
  originalIds,
  conflicts = [],
}: RecipientPickerProps) {
  const [members, setMembers] = useState<Member[]>([]);
  const [loading, setLoading] = useState(true);

  useEffect(() => {
    let cancelled = false;
    api
      .listMembers()
      .then((list) => {
        if (!cancelled) {
          setMembers(list.filter((m) => m.active !== 0));
          setLoading(false);
        }
      })
      .catch((err) => {
        showApiError(err, 'Mitglieder konnten nicht geladen werden');
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  if (loading) {
    return <p className="text-sm text-muted-foreground">Mitglieder werden geladen...</p>;
  }

  const activeIds = members.map((m) => m.id);

  // Quick-select: toggle all
  const allSelected = activeIds.every((id) => selectedIds.includes(id));
  function toggleAll() {
    if (allSelected) {
      onChange([]);
    } else {
      onChange(activeIds);
    }
  }

  // Role quick-select (Musiker + Crew only)
  const roleGroups: Partial<Record<'Musiker' | 'Crew', Member[]>> = {
    Musiker: members.filter((m) => m.role === 'Musiker'),
    Crew: members.filter((m) => m.role === 'Crew'),
  };

  function toggleRole(role: 'Musiker' | 'Crew') {
    const groupIds = (roleGroups[role] ?? []).map((m) => m.id);
    const allGroupSelected = groupIds.every((id) => selectedIds.includes(id));
    if (allGroupSelected) {
      onChange(selectedIds.filter((id) => !groupIds.includes(id)));
    } else {
      const newIds = [...selectedIds];
      for (const id of groupIds) {
        if (!newIds.includes(id)) newIds.push(id);
      }
      onChange(newIds);
    }
  }

  function isRoleSelected(role: 'Musiker' | 'Crew'): boolean {
    const groupIds = (roleGroups[role] ?? []).map((m) => m.id);
    return groupIds.length > 0 && groupIds.every((id) => selectedIds.includes(id));
  }

  // Tag quick-select
  const allTags = Array.from(new Set(members.flatMap((m) => parseTags(m.tags))));

  function getMembersWithTag(tag: string): Member[] {
    return members.filter((m) => parseTags(m.tags).includes(tag));
  }

  function toggleTag(tag: string) {
    const tagMemberIds = getMembersWithTag(tag).map((m) => m.id);
    const allTagSelected = tagMemberIds.every((id) => selectedIds.includes(id));
    if (allTagSelected) {
      onChange(selectedIds.filter((id) => !tagMemberIds.includes(id)));
    } else {
      const newIds = [...selectedIds];
      for (const id of tagMemberIds) {
        if (!newIds.includes(id)) newIds.push(id);
      }
      onChange(newIds);
    }
  }

  function isTagSelected(tag: string): boolean {
    const tagMemberIds = getMembersWithTag(tag).map((m) => m.id);
    return tagMemberIds.length > 0 && tagMemberIds.every((id) => selectedIds.includes(id));
  }

  // Toggle individual member
  function toggleMember(id: number) {
    if (selectedIds.includes(id)) {
      onChange(selectedIds.filter((i) => i !== id));
    } else {
      onChange([...selectedIds, id]);
    }
  }

  // Conflict lookup: returns conflicts for a given member ID
  function getMemberConflicts(memberId: number): ConflictInfo[] {
    return conflicts.filter((c) => c.memberId === memberId);
  }

  // Diff computation (edit mode)
  const addedIds =
    editMode && originalIds ? selectedIds.filter((id) => !originalIds.includes(id)) : [];
  const removedIds =
    editMode && originalIds ? originalIds.filter((id) => !selectedIds.includes(id)) : [];

  const addedMembers = members.filter((m) => addedIds.includes(m.id));
  const removedMembers = members.filter((m) => removedIds.includes(m.id));
  const hasDiff = addedMembers.length > 0 || removedMembers.length > 0;

  // Group members by role for chip display
  const groupedMembers = ROLE_ORDER.map((role) => ({
    role,
    members: members.filter((m) => m.role === role),
  })).filter((g) => g.members.length > 0);

  return (
    <div className="space-y-3">
      {/* Quick-select buttons */}
      <div className="flex flex-wrap gap-1.5">
        {/* Alle */}
        <button
          type="button"
          aria-pressed={allSelected}
          onClick={toggleAll}
          className={cn(
            'px-2.5 py-1 rounded text-xs font-medium border transition-colors',
            allSelected
              ? 'bg-primary text-primary-foreground border-primary'
              : 'border-border text-muted-foreground hover:border-muted-foreground',
          )}
        >
          Alle
        </button>

        {/* Role quick-select */}
        {(['Musiker', 'Crew'] as const).map((role) => {
          if (!roleGroups[role]?.length) return null;
          const selected = isRoleSelected(role);
          return (
            <button
              key={role}
              type="button"
              aria-pressed={selected}
              onClick={() => toggleRole(role)}
              className={cn(
                'px-2.5 py-1 rounded text-xs font-medium border transition-colors',
                selected
                  ? 'text-white border-transparent'
                  : 'border-border text-muted-foreground hover:border-muted-foreground',
              )}
              style={
                selected
                  ? { backgroundColor: ROLE_COLORS[role], borderColor: ROLE_COLORS[role] }
                  : undefined
              }
            >
              Alle {role}
            </button>
          );
        })}

        {/* Tag quick-select */}
        {allTags.map((tag) => {
          const selected = isTagSelected(tag);
          return (
            <button
              key={tag}
              type="button"
              aria-pressed={selected}
              onClick={() => toggleTag(tag)}
              className={cn(
                'px-2.5 py-1 rounded text-xs font-medium border transition-colors',
                selected
                  ? 'bg-secondary text-secondary-foreground border-secondary'
                  : 'border-border text-muted-foreground hover:border-muted-foreground',
              )}
            >
              {tag}
            </button>
          );
        })}
      </div>

      {/* Member chips grouped by role */}
      <div className="space-y-2">
        {groupedMembers.map(({ role, members: roleMembers }) => (
          <div key={role}>
            <p className="text-xs text-muted-foreground mb-1">{role}</p>
            <div className="flex flex-wrap gap-1.5">
              {roleMembers.map((member) => {
                const isSelected = selectedIds.includes(member.id);
                const memberConflicts = getMemberConflicts(member.id);
                const hasConflict = memberConflicts.length > 0;

                // Build conflict label: "Lisa -- Urlaub" or "Lisa -- Urlaub +2 weitere"
                const conflictLabel = hasConflict
                  ? memberConflicts[0].blockerTitle
                    ? `${memberConflicts[0].memberName} \u2013\u2013 ${memberConflicts[0].blockerTitle}${memberConflicts.length > 1 ? ` +${memberConflicts.length - 1} weitere` : ''}`
                    : memberConflicts[0].memberName
                  : null;

                return (
                  <div key={member.id} className="flex flex-col gap-0.5">
                    <button
                      type="button"
                      aria-pressed={isSelected}
                      onClick={() => toggleMember(member.id)}
                      className={cn(
                        'inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border transition-colors',
                        isSelected
                          ? 'text-white border-transparent'
                          : 'border-border text-muted-foreground hover:border-muted-foreground',
                      )}
                      style={
                        isSelected
                          ? {
                              backgroundColor: ROLE_COLORS[member.role] ?? '#6B7280',
                              borderColor: ROLE_COLORS[member.role] ?? '#6B7280',
                            }
                          : undefined
                      }
                    >
                      <span
                        className="w-1.5 h-1.5 rounded-full flex-shrink-0"
                        style={{ backgroundColor: ROLE_COLORS[member.role] ?? '#6B7280' }}
                      />
                      {member.name}
                      {hasConflict && (
                        <TriangleAlert
                          size={14}
                          aria-label="Konflikt"
                          style={{ color: '#EAB308' }}
                          className="flex-shrink-0"
                        />
                      )}
                    </button>
                    {hasConflict && conflictLabel && (
                      <p className="text-[10px] pl-1" style={{ color: '#EAB308' }}>
                        {conflictLabel}
                      </p>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        ))}
      </div>

      {/* Counter — Zaehler nur aktive Mitglieder (sonst '6/5 ausgewaehlt' bei
          gespeicherten Selections von inzwischen deaktivierten Mitgliedern). */}
      <p className="text-xs text-muted-foreground">
        {selectedIds.filter((id) => activeIds.includes(id)).length}/{activeIds.length}{' '}
        Mitglieder ausgewählt
      </p>

      {/* Diff display (edit mode only) */}
      {editMode && hasDiff && (
        <div className="space-y-0.5 text-xs">
          {addedMembers.map((m) => (
            <p key={m.id} className="text-green-600 dark:text-green-400">
              +{m.name} hinzugefügt
            </p>
          ))}
          {removedMembers.map((m) => (
            <p key={m.id} className="text-red-600 dark:text-red-400">
              -{m.name} entfernt
            </p>
          ))}
        </div>
      )}
    </div>
  );
}

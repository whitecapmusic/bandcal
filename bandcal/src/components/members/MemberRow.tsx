import { Pencil, UserX, UserCheck, CircleDot } from 'lucide-react';
import { RoleBadge } from './RoleBadge';
import { type Member, type MemberFeed } from '@/lib/api';
import { cn } from '@/lib/utils';

interface MemberRowProps {
  member: Member;
  feeds: MemberFeed[];
  onEdit: () => void;
  onToggleActive: () => void;
  onRowClick: () => void;
  onRoleClick: (role: string) => void;
}

function getFeedStatus(feeds: MemberFeed[]): 'none' | 'error' | 'active' {
  if (feeds.length === 0) return 'none';
  const activeFeeds = feeds.filter((f) => f.enabled === 1);
  if (activeFeeds.some((f) => f.last_error)) return 'error';
  if (activeFeeds.length > 0) return 'active';
  return 'none';
}

export function MemberRow({ member, feeds, onEdit, onToggleActive, onRowClick, onRoleClick }: MemberRowProps) {
  const isActive = member.active === 1;
  const feedStatus = getFeedStatus(feeds);

  function handleRoleCellClick(e: React.MouseEvent) {
    // Stop propagation so the RoleBadge button click doesn't open detail panel
    e.stopPropagation();
    onRoleClick(member.role);
  }

  return (
    <tr
      onClick={onRowClick}
      className={cn(
        'border-b border-border cursor-pointer hover:bg-muted/50 transition-colors',
        !isActive && 'opacity-40',
      )}
    >
      {/* Name + feed status icon */}
      <td className="px-4 py-3">
        <div className="flex items-center gap-2">
          <span className="text-sm font-medium">{member.name}</span>
          {feedStatus === 'active' && (
            <CircleDot size={12} className="text-green-400 shrink-0" />
          )}
          {feedStatus === 'error' && (
            <CircleDot size={12} className="text-red-400 shrink-0" />
          )}
          {feedStatus === 'none' && (
            <CircleDot size={12} className="text-muted-foreground/40 shrink-0" />
          )}
        </div>
      </td>

      {/* Role badge — intercept click to filter by role */}
      <td className="px-4 py-3" onClick={handleRoleCellClick}>
        <RoleBadge role={member.role} onClick={onRoleClick.bind(null, member.role)} />
      </td>

      {/* Instrument */}
      <td className="px-4 py-3 text-sm text-muted-foreground">
        {member.instrument ?? <span className="opacity-40">&mdash;</span>}
      </td>

      {/* E-Mail */}
      <td className="px-4 py-3 text-sm text-muted-foreground">{member.email}</td>

      {/* Actions */}
      <td className="px-4 py-3">
        <div className="flex items-center gap-1 justify-end">
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onEdit();
            }}
            className="p-1.5 rounded-md hover:bg-accent hover:text-accent-foreground transition-colors text-muted-foreground"
            title="Bearbeiten"
          >
            <Pencil size={14} />
          </button>
          <button
            type="button"
            onClick={(e) => {
              e.stopPropagation();
              onToggleActive();
            }}
            className="p-1.5 rounded-md hover:bg-accent hover:text-accent-foreground transition-colors text-muted-foreground"
            title={isActive ? 'Deaktivieren' : 'Reaktivieren'}
          >
            {isActive ? <UserX size={14} /> : <UserCheck size={14} />}
          </button>
        </div>
      </td>
    </tr>
  );
}

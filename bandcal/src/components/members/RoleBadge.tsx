import { cn } from '@/lib/utils';

const roleColors: Record<string, string> = {
  Manager: 'bg-blue-500/20 text-blue-700 dark:text-blue-400 border border-blue-500/40',
  Musiker: 'bg-purple-500/20 text-purple-700 dark:text-purple-400 border border-purple-500/40',
  Crew: 'bg-gray-500/20 text-gray-700 dark:text-gray-400 border border-gray-500/40',
};

interface RoleBadgeProps {
  role: string;
  onClick?: () => void;
  className?: string;
}

export function RoleBadge({ role, onClick, className }: RoleBadgeProps) {
  const colorClass = roleColors[role] ?? roleColors.Crew;
  const baseClass = cn('text-xs font-medium px-2 py-0.5 rounded-full', colorClass, className);

  if (onClick) {
    return (
      <button
        type="button"
        onClick={(e) => {
          // Nur filtern, die umgebende Zeile soll nicht aufgehen.
          e.stopPropagation();
          onClick();
        }}
        className={cn(baseClass, 'cursor-pointer hover:ring-1 hover:ring-current')}
      >
        {role}
      </button>
    );
  }

  return <span className={baseClass}>{role}</span>;
}

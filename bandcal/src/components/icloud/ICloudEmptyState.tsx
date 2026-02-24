import { useNavigate } from 'react-router';
import { Cloud, Calendar } from 'lucide-react';

interface ICloudEmptyStateProps {
  variant: 'not-connected' | 'empty-calendar';
  calendarName?: string;
}

export function ICloudEmptyState({ variant, calendarName }: ICloudEmptyStateProps) {
  const navigate = useNavigate();

  if (variant === 'not-connected') {
    return (
      <div className="flex flex-col items-center justify-center py-16 gap-4 text-center">
        <div className="w-12 h-12 rounded-full bg-muted flex items-center justify-center">
          <Cloud size={24} className="text-muted-foreground" />
        </div>
        <div className="space-y-1">
          <h3 className="text-base font-semibold">Kein Kalender verbunden</h3>
          <p className="text-sm text-muted-foreground max-w-sm">
            Verbinde deinen iCloud-Kalender in den Einstellungen, um Termine hier zu importieren.
          </p>
        </div>
        <button
          type="button"
          onClick={() => navigate('/settings')}
          className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
        >
          In Einstellungen verbinden
        </button>
      </div>
    );
  }

  return (
    <div className="flex flex-col items-center justify-center py-16 gap-4 text-center">
      <div className="w-12 h-12 rounded-full bg-muted flex items-center justify-center">
        <Calendar size={24} className="text-muted-foreground" />
      </div>
      <div className="space-y-1">
        <h3 className="text-base font-semibold">
          Keine Termine im verbundenen Kalender{calendarName ? ` "${calendarName}"` : ''}
        </h3>
        <p className="text-sm text-muted-foreground max-w-sm">
          Der Kalender enthält keine Termine im angezeigten Zeitraum.
        </p>
      </div>
    </div>
  );
}

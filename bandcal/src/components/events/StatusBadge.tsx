import { useState } from 'react';
import { DropdownMenu } from 'radix-ui';
import { ChevronDown } from 'lucide-react';
import {
  type EventStatus,
  type EventType,
  STATUS_LABELS,
  STATUS_DESCRIPTIONS,
  getStatusColor,
  getStatusTextClass,
  getAvailableStatuses,
} from '@/lib/api';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { useTheme } from '@/hooks/useTheme';

/**
 * Eine gehaltene Enter- oder Leertaste öffnete das Menü, wählte ohne Rückfrage den ersten
 * Status und öffnete wieder. Radix übergeht Tasten, die hier verworfen wurden.
 */
function ignoreRepeatedSelect(event: React.KeyboardEvent) {
  if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault();
}

interface StatusBadgeProps {
  status: EventStatus;
  eventType: EventType;
  onStatusChange: (newStatus: EventStatus) => void;
  disabled?: boolean;
}

export function StatusBadge({ status, eventType, onStatusChange, disabled }: StatusBadgeProps) {
  const [dropdownOpen, setDropdownOpen] = useState(false);
  const { theme } = useTheme();
  const isDark = theme === 'dark';

  const otherStatuses = getAvailableStatuses(eventType, status);
  const isFinal = status === 'CANCELLED';
  const badgeColor = getStatusColor(status, isDark);

  // [EVT-06 / D-05] Auch „Abgesagt“ geht direkt an den Aufrufer: der eine
  // Absage-Dialog (CancelDialog) liegt eine Ebene höher und setzt den Status erst
  // nach der Bestätigung dort.
  function handleSelect(newStatus: EventStatus) {
    onStatusChange(newStatus);
  }

  return (
    <>
      <TooltipProvider delayDuration={400}>
        <Tooltip open={dropdownOpen ? false : undefined}>
          <TooltipTrigger asChild>
            <span>
              <DropdownMenu.Root open={dropdownOpen} onOpenChange={setDropdownOpen}>
                <DropdownMenu.Trigger
                  asChild
                  disabled={disabled || isFinal}
                  onKeyDown={ignoreRepeatedSelect}
                >
                  <button
                    type="button"
                    className={`inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs font-medium transition-shadow enabled:hover:ring-2 enabled:hover:ring-foreground/30 disabled:cursor-default disabled:opacity-70 ${getStatusTextClass(status, isDark)}`}
                    style={{ backgroundColor: badgeColor }}
                  >
                    {STATUS_LABELS[status]}
                    {!disabled && !isFinal && <ChevronDown size={10} />}
                  </button>
                </DropdownMenu.Trigger>

                <DropdownMenu.Portal>
                  <DropdownMenu.Content
                    className="z-[200] min-w-[140px] rounded-md border border-border bg-popover text-popover-foreground shadow-md py-1"
                    align="start"
                    sideOffset={4}
                  >
                    {otherStatuses.map((s) => (
                      <DropdownMenu.Item
                        key={s}
                        onSelect={() => handleSelect(s)}
                        onKeyDown={ignoreRepeatedSelect}
                        className="px-3 py-1.5 text-sm cursor-pointer outline-none data-[highlighted]:bg-accent data-[highlighted]:text-accent-foreground data-[highlighted]:ring-2 data-[highlighted]:ring-inset data-[highlighted]:ring-foreground flex items-center gap-2"
                      >
                        <span
                          className="w-2 h-2 rounded-full flex-shrink-0"
                          style={{ backgroundColor: getStatusColor(s, isDark) }}
                        />
                        {STATUS_LABELS[s]}
                      </DropdownMenu.Item>
                    ))}
                  </DropdownMenu.Content>
                </DropdownMenu.Portal>
              </DropdownMenu.Root>
            </span>
          </TooltipTrigger>
          <TooltipContent side="bottom" className="text-xs">
            {STATUS_DESCRIPTIONS[status]}
          </TooltipContent>
        </Tooltip>
      </TooltipProvider>
    </>
  );
}

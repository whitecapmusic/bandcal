import { useState } from 'react';
import { DropdownMenu, AlertDialog } from 'radix-ui';
import { ChevronDown } from 'lucide-react';
import {
  type EventStatus,
  type EventType,
  STATUS_LABELS,
  STATUS_DESCRIPTIONS,
  getStatusColor,
  getAvailableStatuses,
} from '@/lib/api';
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip';
import { useTheme } from '@/hooks/useTheme';

interface StatusBadgeProps {
  status: EventStatus;
  eventType: EventType;
  onStatusChange: (newStatus: EventStatus) => void;
  disabled?: boolean;
}

export function StatusBadge({ status, eventType, onStatusChange, disabled }: StatusBadgeProps) {
  const [pendingStatus, setPendingStatus] = useState<EventStatus | null>(null);
  const [cancelConfirmOpen, setCancelConfirmOpen] = useState(false);
  const [dropdownOpen, setDropdownOpen] = useState(false);
  const { theme } = useTheme();
  const isDark = theme === 'dark';

  const otherStatuses = getAvailableStatuses(eventType, status);
  const isFinal = status === 'CANCELLED';
  const badgeColor = getStatusColor(status, isDark);

  function handleSelect(newStatus: EventStatus) {
    if (newStatus === 'CANCELLED') {
      setPendingStatus(newStatus);
      setCancelConfirmOpen(true);
    } else {
      onStatusChange(newStatus);
    }
  }

  function handleConfirmCancel() {
    if (pendingStatus) {
      onStatusChange(pendingStatus);
      setPendingStatus(null);
    }
    setCancelConfirmOpen(false);
  }

  function handleAbortCancel() {
    setPendingStatus(null);
    setCancelConfirmOpen(false);
  }

  return (
    <>
      <TooltipProvider delayDuration={400}>
        <Tooltip open={dropdownOpen ? false : undefined}>
          <TooltipTrigger asChild>
            <span>
              <DropdownMenu.Root open={dropdownOpen} onOpenChange={setDropdownOpen}>
                <DropdownMenu.Trigger asChild disabled={disabled || isFinal}>
                  <button
                    type="button"
                    className={`inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-xs font-medium transition-opacity hover:opacity-90 disabled:cursor-default disabled:opacity-70 ${status === 'CANCELLED' && isDark ? 'text-black' : 'text-white'}`}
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
                        className="px-3 py-1.5 text-sm cursor-pointer outline-none hover:bg-accent hover:text-accent-foreground flex items-center gap-2"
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

      {/* Abgesagt confirmation dialog -- final, cannot be undone */}
      <AlertDialog.Root open={cancelConfirmOpen} onOpenChange={setCancelConfirmOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[300] bg-black/50" />
          <AlertDialog.Content className="fixed left-1/2 top-1/2 z-[300] -translate-x-1/2 -translate-y-1/2 w-[380px] rounded-lg border border-border bg-card p-6 shadow-xl">
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Termin wirklich absagen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              Diese Aktion kann nicht rückgängig gemacht werden.
            </AlertDialog.Description>
            <div className="flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  onClick={handleAbortCancel}
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                >
                  Abbrechen
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={handleConfirmCancel}
                  className="px-4 py-2 rounded-md bg-destructive text-white text-sm font-medium hover:bg-destructive/90 transition-colors"
                >
                  Absagen
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
}

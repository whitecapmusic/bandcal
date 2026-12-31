import { X } from 'lucide-react';
import { Dialog } from 'radix-ui';
import { useReturnFocus } from '@/hooks/useReturnFocus';
import { cn } from '@/lib/utils';

// D-28: nur Tasten aufführen, die wirklich etwas tun. Die Nummern folgen der
// Reihenfolge der Seitenleiste.
export const SHORTCUTS: { keys: string; label: string }[] = [
  { keys: 'Strg+1', label: 'Dashboard' },
  { keys: 'Strg+2', label: 'Mitglieder' },
  { keys: 'Strg+3', label: 'Sperrtermine' },
  { keys: 'Strg+4', label: 'Termine' },
  { keys: 'Strg+5', label: 'Kalender' },
  { keys: 'Strg+6', label: 'Einstellungen' },
  { keys: 'Strg+N', label: 'Neuer Termin' },
  { keys: 'Strg+S', label: 'Synchronisieren, ohne E-Mails' },
  { keys: 'Strg+F', label: 'Suchen' },
  { keys: 'Alt+T', label: 'Zur Meldung springen' },
  { keys: 'Esc', label: 'Dialog schließen' },
];

interface ShortcutsDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

export function ShortcutsDialog({ open, onOpenChange }: ShortcutsDialogProps) {
  const returnFocus = useReturnFocus();

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
        <Dialog.Content
          {...returnFocus}
          aria-describedby={undefined}
          className={cn(
            'fixed left-1/2 top-1/2 z-50 -translate-x-1/2 -translate-y-1/2',
            'w-[420px] max-h-[85vh] overflow-y-auto',
            'rounded-lg border border-border bg-card shadow-xl',
            'data-[state=open]:animate-in data-[state=closed]:animate-out',
            'data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0',
            'data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
          )}
        >
          <div className="flex items-center justify-between px-6 pt-6 pb-4 border-b border-border">
            <Dialog.Title className="text-lg font-semibold">Tastenkürzel</Dialog.Title>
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

          <dl className="grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-2 px-6 py-5 text-sm">
            {SHORTCUTS.map(({ keys, label }) => (
              <div key={keys} className="contents">
                <dt>
                  <kbd className="rounded border border-border bg-muted px-1.5 py-0.5 font-mono text-xs">
                    {keys}
                  </kbd>
                </dt>
                <dd>{label}</dd>
              </div>
            ))}
          </dl>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

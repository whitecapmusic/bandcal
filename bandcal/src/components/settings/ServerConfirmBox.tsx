import { useId, useState } from 'react';
import { TriangleAlert } from 'lucide-react';
import { Button } from '@/components/ui/button';

interface ServerConfirmBoxProps {
  /** Die Ziele, an die das Passwort ginge. Werden nur als Text ausgegeben. */
  servers: string[];
  /** Zusätzliche Warnung oder Erklärung. */
  note?: string;
  /** Ohne Funktion gibt es keinen Knopf „Server bestätigen“. */
  onConfirm?: () => Promise<void>;
  /** Beschriftung des Auswegs. */
  exitLabel?: string;
  onExit?: () => void;
  exitDisabled?: boolean;
}

/** D-25: gemeinsamer Hinweis für einen noch nicht bestätigten Server. */
export function ServerConfirmBox({
  servers,
  note,
  onConfirm,
  exitLabel,
  onExit,
  exitDisabled = false,
}: ServerConfirmBoxProps) {
  const [busy, setBusy] = useState(false);
  const titleId = useId();

  async function handleConfirm() {
    if (!onConfirm) return;
    setBusy(true);
    try {
      await onConfirm();
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      role="group"
      aria-labelledby={titleId}
      className="rounded-md border border-amber-500/30 bg-amber-500/10 px-4 py-3 space-y-2"
    >
      <div className="flex gap-2">
        <TriangleAlert size={16} className="text-amber-600 dark:text-amber-400 shrink-0 mt-0.5" />
        <div className="min-w-0 flex-1 space-y-1.5">
          <p id={titleId} className="text-sm font-semibold text-amber-700 dark:text-amber-300">
            Server noch nicht bestätigt
          </p>
          {servers.map((server) => (
            <p key={server} className="font-mono text-sm text-foreground break-all">
              {server}
            </p>
          ))}
          <p className="text-xs text-amber-700 dark:text-amber-300">
            BandCal sendet dein Passwort erst dorthin, wenn du den Server bestätigst. Bestätige nur,
            wenn du ihn kennst.
          </p>
          {note && <p className="text-xs font-medium text-amber-700 dark:text-amber-300">{note}</p>}
        </div>
      </div>
      {(onConfirm || onExit) && (
        <div className="flex flex-wrap gap-2 pl-6">
          {onConfirm && (
            <Button type="button" size="sm" onClick={handleConfirm} disabled={busy}>
              Server bestätigen
            </Button>
          )}
          {onExit && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={onExit}
              disabled={busy || exitDisabled}
            >
              {exitLabel}
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

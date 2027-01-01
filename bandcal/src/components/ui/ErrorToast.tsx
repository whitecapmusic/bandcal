import { useState } from 'react';
import { toast } from 'sonner';
import { X, ChevronDown, ChevronUp, OctagonX } from 'lucide-react';

interface ErrorToastProps {
  id: string | number;
  message: string;
  details: string;
}

export function ErrorToast({ id, message, details }: ErrorToastProps) {
  const [expanded, setExpanded] = useState(false);

  return (
    <div className="w-[356px] rounded-lg border border-red-500/30 bg-red-950/90 p-4 text-sm text-red-100 shadow-lg">
      <div className="flex items-start gap-3">
        <OctagonX className="size-4 mt-0.5 shrink-0 text-red-400" />
        <div className="flex-1 min-w-0">
          <p className="font-medium">{message}</p>
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
            className="mt-1 flex items-center gap-1 text-xs text-red-300 hover:text-red-100 transition-colors"
          >
            {expanded ? <ChevronUp className="size-3" /> : <ChevronDown className="size-3" />}
            {expanded ? 'Details ausblenden' : 'Details anzeigen'}
          </button>
          {expanded && (
            <pre className="mt-2 whitespace-pre-wrap break-all text-xs text-red-300/80 bg-red-950/50 rounded p-2 max-h-32 overflow-y-auto">
              {details}
            </pre>
          )}
        </div>
        <button
          type="button"
          onClick={() => toast.dismiss(id)}
          aria-label="Fehler schließen"
          className="shrink-0 text-red-400 hover:text-red-100 transition-colors"
        >
          <X className="size-4" />
        </button>
      </div>
    </div>
  );
}

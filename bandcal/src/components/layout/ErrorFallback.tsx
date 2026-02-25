import { useState } from 'react';
import { AlertTriangle, RotateCcw, ChevronDown, ChevronUp } from 'lucide-react';

interface ErrorFallbackProps {
  error: Error;
  resetErrorBoundary: () => void;
}

export function ErrorFallback({ error, resetErrorBoundary }: ErrorFallbackProps) {
  const [showDetails, setShowDetails] = useState(false);

  return (
    <div className="flex flex-col items-center justify-center h-full p-8 text-center gap-4">
      <AlertTriangle size={48} className="text-amber-500" />
      <h2 className="text-xl font-semibold">
        Ups, da ist etwas schiefgelaufen!
      </h2>
      <p className="text-muted-foreground max-w-md">
        Klicke auf Neu laden und es geht weiter.
      </p>
      <button
        onClick={resetErrorBoundary}
        className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground font-medium hover:bg-primary/90 transition-colors"
      >
        <RotateCcw size={16} />
        Neu laden
      </button>

      <button
        onClick={() => setShowDetails(v => !v)}
        className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground transition-colors mt-4"
      >
        Technische Details
        {showDetails ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
      </button>
      {showDetails && (
        <pre className="mt-2 max-w-lg max-h-48 overflow-auto text-left text-xs bg-muted p-4 rounded-md font-mono whitespace-pre-wrap break-words">
          {error.message}
          {'\n\n'}
          {error.stack}
        </pre>
      )}
    </div>
  );
}

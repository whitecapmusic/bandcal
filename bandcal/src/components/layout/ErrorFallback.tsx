import { useEffect, useRef, useState } from 'react';
import type { FallbackProps } from 'react-error-boundary';
import { AlertTriangle, RotateCcw, ChevronDown, ChevronUp } from 'lucide-react';

export function ErrorFallback({ error, resetErrorBoundary }: FallbackProps) {
  const [showDetails, setShowDetails] = useState(false);
  const resetButtonRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    resetButtonRef.current?.focus();
  }, []);

  const errorMessage = error instanceof Error ? error.message : String(error);
  const errorStack = error instanceof Error ? error.stack : undefined;

  return (
    <div
      role="alert"
      className="flex flex-col items-center justify-center h-full p-8 text-center gap-4"
    >
      <AlertTriangle size={48} className="text-amber-500" aria-hidden="true" />
      <h2 className="text-xl font-semibold">Ups, da ist etwas schiefgelaufen!</h2>
      <p className="text-muted-foreground max-w-md">Klicke auf Neu laden und es geht weiter.</p>
      <button
        ref={resetButtonRef}
        type="button"
        onClick={resetErrorBoundary}
        className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground font-medium hover:bg-primary/90 transition-colors"
      >
        <RotateCcw size={16} aria-hidden="true" />
        Neu laden
      </button>

      <button
        type="button"
        onClick={() => setShowDetails((v) => !v)}
        aria-expanded={showDetails}
        aria-controls="error-fallback-details"
        className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground transition-colors mt-4"
      >
        Technische Details
        {showDetails ? (
          <ChevronUp size={12} aria-hidden="true" />
        ) : (
          <ChevronDown size={12} aria-hidden="true" />
        )}
      </button>
      {showDetails && (
        <section id="error-fallback-details" aria-label="Fehlerdetails">
          <pre className="mt-2 max-w-lg max-h-48 overflow-auto text-left text-xs bg-muted p-4 rounded-md font-mono whitespace-pre-wrap break-words">
            {errorMessage}
            {errorStack && `\n\n${errorStack}`}
          </pre>
        </section>
      )}
    </div>
  );
}

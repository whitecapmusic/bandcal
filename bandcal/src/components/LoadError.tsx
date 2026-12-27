import { RefreshCw } from 'lucide-react';

/** Steht statt des Leertexts, wenn schon das erste Laden gescheitert ist. */
export function LoadError({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <div className="flex-1 flex flex-col items-center justify-center gap-4 py-12 text-muted-foreground">
      <p role="alert" className="text-base">
        {message}
      </p>
      <button
        type="button"
        onClick={onRetry}
        className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
      >
        <RefreshCw size={16} />
        Erneut versuchen
      </button>
    </div>
  );
}

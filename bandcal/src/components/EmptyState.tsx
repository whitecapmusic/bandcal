interface EmptyStateProps {
  title: string;
  hint?: string;
  actionLabel: string;
  onAction: () => void;
}

/** Leerer oder leer gefilterter Bestand: sagt, was los ist, und bietet den nächsten Schritt an. */
export function EmptyState({ title, hint, actionLabel, onAction }: EmptyStateProps) {
  return (
    <div className="flex-1 flex flex-col items-center justify-center gap-4 py-12 text-center text-muted-foreground">
      <div>
        <p className="text-base">{title}</p>
        {hint && <p className="text-xs mt-1">{hint}</p>}
      </div>
      <button
        type="button"
        onClick={onAction}
        className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
      >
        {actionLabel}
      </button>
    </div>
  );
}

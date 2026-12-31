/** Platzhalter-Zeilen, solange eine Liste noch nie geladen wurde. */
export function ListSkeleton({ rows = 5, label }: { rows?: number; label: string }) {
  return (
    <div role="status" aria-label={label} className="space-y-3">
      {Array.from({ length: rows }).map((_, i) => (
        <div key={i} aria-hidden="true" className="h-16 rounded-lg bg-muted animate-pulse" />
      ))}
    </div>
  );
}

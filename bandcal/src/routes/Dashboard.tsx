export default function Dashboard() {
  return (
    <div className="page-enter p-8">
      <div className="mb-8">
        <h1 className="text-3xl font-bold text-foreground mb-2">Dashboard</h1>
        <p className="text-muted-foreground text-base">
          Ubersicht uber alle Bandtermine und Mitglieder-Konflikte.
        </p>
      </div>

      {/* Placeholder card */}
      <div className="rounded-lg border border-border bg-card p-6 shadow-sm max-w-md">
        <div className="flex items-center gap-3 mb-3">
          <div className="w-2 h-8 rounded-full bg-primary shrink-0" />
          <h2 className="text-lg font-semibold text-card-foreground">Kommt in Phase 6</h2>
        </div>
        <p className="text-muted-foreground text-sm leading-relaxed">
          Das Dashboard mit Terminubersicht, Konflikt-Warnungen und Statistiken
          wird in Phase 6 fertiggestellt.
        </p>
      </div>
    </div>
  );
}

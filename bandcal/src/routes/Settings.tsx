export default function Settings() {
  return (
    <div className="page-enter p-8">
      <div className="mb-8">
        <h1 className="text-3xl font-bold text-foreground mb-2">Einstellungen</h1>
        <p className="text-muted-foreground text-base">
          Organizer-Profil, SMTP-Konfiguration und App-Einstellungen.
        </p>
      </div>

      {/* Placeholder card */}
      <div className="rounded-lg border border-border bg-card p-6 shadow-sm max-w-md">
        <div className="flex items-center gap-3 mb-3">
          <div className="w-2 h-8 rounded-full bg-primary shrink-0" />
          <h2 className="text-lg font-semibold text-card-foreground">Wird in Plan 03 gebaut</h2>
        </div>
        <p className="text-muted-foreground text-sm leading-relaxed">
          Die vollstandige Einstellungsseite mit SMTP-Konfiguration, Organizer-Profil
          und Verbindungstest wird in Plan 01-03 implementiert.
        </p>
      </div>
    </div>
  );
}

import { Sun, Moon, Upload, Trash2 } from 'lucide-react';
import { useRef, useState, useEffect } from 'react';
import { toast } from 'sonner';
import { Settings, api } from '@/lib/api';
import { showApiError } from '@/lib/errors';
import { SettingsField } from './SettingsField';
import { useTheme } from '@/hooks/useTheme';
import { useSettings } from '@/hooks/useSettings';
import { settingsPatchFor } from '@/lib/settingsPatch';
import { BackupSection } from './BackupSection';
import { DatabasePathSection } from './DatabasePathSection';
import { FactoryResetSection } from './FactoryResetSection';

interface GeneralTabProps {
  settings: Settings;
  refresh: () => void;
}

// CRED-02: client-side counterpart to the server-side 5 MB limit
// (upload_band_logo, Plan 04-03) -- rejects an oversized file before the
// FileReader/base64 round-trip inflates it ~33% over the IPC boundary. The
// server-side check remains the authoritative one; this only saves the
// wasted work for the common case.
const MAX_LOGO_BYTES = 5 * 1024 * 1024;

export function GeneralTab({ settings, refresh }: GeneralTabProps) {
  const { theme, toggle } = useTheme();
  const [logoPreview, setLogoPreview] = useState<string | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    api
      .getBandLogo()
      .then((data) => {
        if (data) setLogoPreview('data:image/png;base64,' + data);
      })
      .catch(() => {
        /* non-critical */
      });
  }, []);

  function handleLogoUpload(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file) return;
    if (file.size > MAX_LOGO_BYTES) {
      toast.error('Logo-Upload: Die Datei ist zu groß (max. 5 MB).');
      e.target.value = '';
      return;
    }
    const reader = new FileReader();
    reader.onload = async () => {
      const dataUrl = reader.result as string;
      const base64 = dataUrl.split(',')[1];
      try {
        await api.uploadBandLogo(base64);
        setLogoPreview(dataUrl);
        window.dispatchEvent(new Event('bandcal:logo-changed'));
        refresh();
      } catch (err) {
        showApiError(err, 'Logo-Upload');
      }
    };
    reader.readAsDataURL(file);
    // Reset input so same file can be re-selected
    e.target.value = '';
  }

  async function handleLogoRemove() {
    try {
      await api.removeBandLogo();
      setLogoPreview(null);
      window.dispatchEvent(new Event('bandcal:logo-changed'));
      refresh();
    } catch (err) {
      showApiError(err, 'Logo entfernen');
    }
  }

  function handleThemeToggle() {
    toggle(); // toggles DOM class + persists to DB via useTheme
    // useTheme already calls api.updateSetting('theme', ...) internally
    refresh();
  }

  return (
    <div className="space-y-8">
      {/* Section: Band-Logo */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Band-Logo
        </h3>
        <div className="flex items-center gap-4">
          {logoPreview ? (
            <img
              src={logoPreview}
              alt="Band-Logo"
              className="h-16 w-16 rounded-md object-cover border border-border"
            />
          ) : (
            <div className="h-16 w-16 rounded-md border border-dashed border-border flex items-center justify-center text-muted-foreground">
              <Upload size={20} />
            </div>
          )}
          <div className="space-y-2">
            <input
              ref={fileInputRef}
              type="file"
              accept="image/png,image/jpeg,image/webp"
              className="hidden"
              onChange={handleLogoUpload}
            />
            <button
              type="button"
              onClick={() => fileInputRef.current?.click()}
              className="flex items-center gap-2 px-3 py-2 rounded-md border border-border bg-card hover:bg-secondary transition-colors text-sm font-medium text-foreground"
            >
              <Upload size={15} />
              {logoPreview ? 'Logo ersetzen' : 'Logo hochladen'}
            </button>
            {logoPreview && (
              <button
                type="button"
                onClick={handleLogoRemove}
                className="flex items-center gap-2 px-3 py-1.5 rounded-md text-sm text-destructive hover:bg-destructive/10 transition-colors"
              >
                <Trash2 size={14} />
                Entfernen
              </button>
            )}
            <p className="text-xs text-muted-foreground">
              PNG, JPEG oder WebP. Wird in der Seitenleiste angezeigt.
            </p>
          </div>
        </div>
      </section>

      {/* Section: Darstellung */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Darstellung
        </h3>
        <div className="space-y-3">
          <div className="flex items-center justify-between">
            <div>
              <p className="text-sm font-medium text-foreground">Erscheinungsbild</p>
              <p className="text-xs text-muted-foreground mt-0.5">
                {theme === 'dark' ? 'Dunkles Design aktiv' : 'Helles Design aktiv'}
              </p>
            </div>
            <button
              type="button"
              onClick={handleThemeToggle}
              className="flex items-center gap-2 px-3 py-2 rounded-md border border-border bg-card hover:bg-secondary transition-colors text-sm font-medium text-foreground"
              aria-label="Design wechseln"
            >
              {theme === 'dark' ? (
                <>
                  <Sun size={15} />
                  Hell
                </>
              ) : (
                <>
                  <Moon size={15} />
                  Dunkel
                </>
              )}
            </button>
          </div>
        </div>
      </section>

      {/* Section: Zeitzone */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Zeitzone
        </h3>
        <div className="max-w-sm">
          <SettingsField
            label="Standard-Zeitzone"
            settingsKey="timezone"
            value={settings.timezone}
            placeholder="Europe/Berlin"
            description="Wird für die Darstellung von Terminen und iCalendar-Einladungen verwendet."
          />
        </div>
      </section>

      {/* Section: Absender */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Absender
        </h3>
        <div className="max-w-sm space-y-4">
          <SettingsField
            label="Absendername"
            settingsKey="organizer_name"
            value={settings.organizer_name}
            placeholder="z.B. Max Mustermann"
          />
          <SettingsField
            label="Absender-E-Mail"
            settingsKey="organizer_email"
            value={settings.organizer_email}
            placeholder="z.B. max@band.de"
            description="Diese E-Mail wird als ORGANIZER in Kalendereinladungen verwendet und muss mit dem SMTP-Absender übereinstimmen."
          />
          <SettingsField
            label="Bandname"
            settingsKey="band_name"
            value={settings.band_name}
            placeholder="z.B. The Funkateers"
          />
        </div>
      </section>

      {/* Section: Termin-Typen */}
      <EventTypesSection settings={settings} refresh={refresh} />

      {/* Section: Datenschutz */}
      <section>
        <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
          Datenschutz
        </h3>
        <div className="max-w-lg space-y-2 text-sm leading-relaxed text-foreground">
          <p>
            Du verwaltest in BandCal Daten anderer Personen. Diese Dienste sind daran beteiligt:
          </p>
          <ul className="list-disc space-y-2 pl-4">
            <li>
              <span className="font-semibold">E-Mail:</span> Einladungen und Absagen gehen über
              deinen Mailserver. Sie enthalten Titel, Ort, Beschreibung und Zeiten des Termins, bei
              Absagen auch den angegebenen Grund. Die Kalenderdatei darin enthält Namen und
              E-Mail-Adressen der eingeladenen Mitglieder außer Managern, bei Absagen auch früher
              eingeladener. Die Empfänger können sich also gegenseitig sehen. Der eingestellte
              Absender steht als Organisator darin, und der Mailserver sieht den Namen deines
              Rechners.
            </li>
            <li>
              <span className="font-semibold">iCloud-Kalender:</span> Verbindest du iCloud (oder
              einen anderen CalDAV-Server), überträgt BandCal dorthin Titel, Typ, Status, Ort,
              Beschreibung, Zeiten und Teilnehmernamen deiner Termine, auch die Namen von Managern
              und inaktiven Mitgliedern. Sperrtermine erscheinen dort mit Initialen.
            </li>
            <li>
              <span className="font-semibold">Kalender-Feeds:</span> Die Kalender deiner Mitglieder
              ruft BandCal direkt bei deren Anbietern ab.
            </li>
          </ul>
          <p>
            Fehlt auf dem Rechner die Komponente WebView2, lädt der Installer sie von Microsoft.
            BandCal selbst enthält keine Nutzungsanalyse und keinen automatischen Updater.
          </p>
        </div>
      </section>

      <BackupSection />
      <DatabasePathSection />
      <FactoryResetSection />
    </div>
  );
}

const EVENT_TYPE_OPTIONS = [
  { key: 'gig', label: 'Gig', disabled: true },
  { key: 'probe', label: 'Probe', disabled: false },
  { key: 'meeting', label: 'Meeting', disabled: false },
  { key: 'sonstiges', label: 'Sonstiges', disabled: false },
] as const;

function EventTypesSection({ settings, refresh }: { settings: Settings; refresh: () => void }) {
  const { applyLocalSettingsPatch } = useSettings();
  const enabledSet = new Set(settings.enabled_event_types.split(',').filter(Boolean));
  // Gig is always enabled
  enabledSet.add('gig');

  async function handleToggle(key: string, checked: boolean) {
    const next = new Set(enabledSet);
    if (checked) {
      next.add(key);
    } else {
      next.delete(key);
    }
    // Always include gig
    next.add('gig');
    const value = Array.from(next).join(',');
    try {
      await api.updateSetting('enabled_event_types', value);
      applyLocalSettingsPatch(settingsPatchFor('enabled_event_types', value));
      refresh();
    } catch (err) {
      showApiError(err, 'Termin-Typen');
    }
  }

  return (
    <section>
      <h3 className="text-sm font-semibold text-muted-foreground uppercase tracking-wider mb-4">
        Termin-Typen
      </h3>
      <p className="text-xs text-muted-foreground mb-3">
        Nur aktivierte Typen werden im Termin-Dialog angezeigt.
      </p>
      <div className="space-y-2">
        {EVENT_TYPE_OPTIONS.map((opt) => (
          <label key={opt.key} className="flex items-center gap-3 cursor-pointer">
            <input
              type="checkbox"
              checked={enabledSet.has(opt.key)}
              disabled={opt.disabled}
              onChange={(e) => handleToggle(opt.key, e.target.checked)}
              className="h-4 w-4 rounded border-border text-primary focus:ring-primary disabled:opacity-50"
            />
            <span className="text-sm text-foreground">
              {opt.label}
              {opt.disabled && <span className="text-muted-foreground ml-1">(Standard)</span>}
            </span>
          </label>
        ))}
      </div>
    </section>
  );
}

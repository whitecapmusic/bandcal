import { Sun, Moon } from 'lucide-react';
import { Settings } from '@/lib/api';
import { SettingsField } from './SettingsField';
import { useTheme } from '@/hooks/useTheme';
import { FactoryResetSection } from './FactoryResetSection';

interface GeneralTabProps {
  settings: Settings;
  refresh: () => void;
}

export function GeneralTab({ settings, refresh }: GeneralTabProps) {
  const { theme, toggle } = useTheme();

  async function handleThemeToggle() {
    toggle(); // toggles DOM class + persists to DB via useTheme
    // useTheme already calls api.updateSetting('theme', ...) internally
    refresh();
  }

  return (
    <div className="space-y-8">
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
            description="Wird fur die Darstellung von Terminen und iCalendar-Einladungen verwendet."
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
            description="Diese E-Mail wird als ORGANIZER in Kalendereinladungen verwendet und muss mit dem SMTP-Absender ubereinstimmen."
          />
          <SettingsField
            label="Bandname"
            settingsKey="band_name"
            value={settings.band_name}
            placeholder="z.B. The Funkateers"
          />
        </div>
      </section>

      <FactoryResetSection />
    </div>
  );
}

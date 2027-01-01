import { useEffect } from 'react';
import {
  CircleCheckIcon,
  InfoIcon,
  Loader2Icon,
  OctagonXIcon,
  TriangleAlertIcon,
} from 'lucide-react';
import { Toaster as Sonner, type ToasterProps } from 'sonner';
import { useSettings } from '@/hooks/useSettings';
import { exemptToastsFromFocusTrap } from '@/lib/toastOutside';

const Toaster = ({ ...props }: ToasterProps) => {
  // Derive theme reactively from SettingsContext (not a render-time DOM snapshot).
  const { settings } = useSettings();
  const theme: ToasterProps['theme'] = settings?.theme === 'light' ? 'light' : 'dark';

  useEffect(exemptToastsFromFocusTrap, []);

  return (
    <Sonner
      theme={theme}
      className="toaster group"
      // Undo toasts must stay reachable when several entries are deleted in a row.
      visibleToasts={6}
      containerAriaLabel="Meldungen"
      toastOptions={{
        duration: 5000,
      }}
      icons={{
        success: <CircleCheckIcon className="size-4" />,
        info: <InfoIcon className="size-4" />,
        warning: <TriangleAlertIcon className="size-4" />,
        error: <OctagonXIcon className="size-4" />,
        loading: <Loader2Icon className="size-4 animate-spin" />,
      }}
      style={
        {
          '--normal-bg': 'var(--popover)',
          '--normal-text': 'var(--popover-foreground)',
          '--normal-border': 'var(--border)',
          '--border-radius': 'var(--radius)',
        } as React.CSSProperties
      }
      {...props}
    />
  );
};

export { Toaster };

import { lazy, type ComponentType } from 'react';

/**
 * `React.lazy` mit Vorladen.
 *
 * React hält das Aufdecken nach einem Fallback rund 300 ms zurück, reines `lazy`
 * zeigt deshalb beim ersten Öffnen einer Seite so lange eine leere Fläche. Ist
 * das Modul vorgeladen, bekommt `lazy` ein synchron auflösendes Thenable und
 * suspendiert nicht. Dieses Verhalten ist nicht dokumentiert (React 19.2);
 * lazyWithPreload.test.tsx meldet, wenn es sich ändert.
 */
export function lazyWithPreload<P extends object>(
  factory: () => Promise<{ default: ComponentType<P> }>,
) {
  let loaded: { default: ComponentType<P> } | undefined;
  const preload = () => factory().then((m) => (loaded = m));
  const Component = lazy(() =>
    loaded
      ? ({
          then: (resolve: (m: typeof loaded) => void) => resolve(loaded),
        } as unknown as Promise<typeof loaded>)
      : preload(),
  );
  return Object.assign(Component, { preload });
}

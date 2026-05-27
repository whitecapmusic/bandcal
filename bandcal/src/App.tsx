import { lazy, Suspense } from 'react';
import { createHashRouter, RouterProvider } from 'react-router';
import { ErrorBoundary } from 'react-error-boundary';
import AppShell from './components/layout/AppShell';
import { ErrorFallback } from './components/layout/ErrorFallback';
import Dashboard from './routes/Dashboard';
import Members from './routes/Members';
import Events from './routes/Events';
import Sperrtermine from './routes/Sperrtermine';
import Settings from './routes/Settings';

// LOW-025: keep the DEV-only RouteCrasher out of the production bundle.
// `import.meta.env.DEV` is a constant Vite folds at build time, so the
// `lazy(() => import(...))` branch is tree-shaken in `npm run build` and
// the chunk for RouteCrasher is never emitted.
const RouteCrasher = import.meta.env.DEV
  ? lazy(() =>
      import('./components/debug/RouteCrasher').then((m) => ({ default: m.RouteCrasher })),
    )
  : null;

const router = createHashRouter([
  {
    path: '/',
    element: <AppShell />,
    children: [
      { index: true, element: <Dashboard /> },
      { path: 'members', element: <Members /> },
      { path: 'events', element: <Events /> },
      { path: 'calendar', element: <Events defaultView="calendar" /> },
      { path: 'blockers', element: <Sperrtermine /> },
      { path: 'settings', element: <Settings /> },
    ],
  },
]);

/**
 * Phase 14 / D-10: DEV-only route crasher for ErrorBoundary smoke tests.
 * Visiting any URL with `debug=crash` in the hash fragment renders a
 * component that throws during render, verifying the root-level boundary.
 * In production builds the `import.meta.env.DEV` branch is dead code; the
 * RouteCrasher import itself is tiny (~17 lines) and never executed.
 */
function DevCrashProbe() {
  if (!import.meta.env.DEV) return null;
  if (!window.location.hash.includes('debug=crash')) return null;
  if (!RouteCrasher) return null;
  return (
    <Suspense fallback={null}>
      <RouteCrasher />
    </Suspense>
  );
}

/**
 * Phase 14 / D-07, D-08:
 * Root-level ErrorBoundary around RouterProvider. Catches render exceptions
 * in AppShell chrome (Sidebar, Header, SettingsProvider, SyncProvider) that
 * the inner Outlet-level boundary in AppShell.tsx cannot see. Reset strategy
 * is a hard window.location.reload() per D-08 (consistent with the inner
 * boundary). We intentionally do NOT migrate to react-router `errorElement`
 * (D-09) because that only catches loader/action errors, not render throws.
 */
function App() {
  return (
    <ErrorBoundary FallbackComponent={ErrorFallback} onReset={() => window.location.reload()}>
      <DevCrashProbe />
      <RouterProvider router={router} />
    </ErrorBoundary>
  );
}

export default App;

/**
 * RouteCrasher — DEV-only test utility for verifying ErrorBoundary coverage.
 *
 * Activation: DEV build + URL hash contains `debug=crash`.
 * Usage from App.tsx:
 *   if (import.meta.env.DEV && window.location.hash.includes('debug=crash')) {
 *     return <RouteCrasher />;
 *   }
 *
 * Per Phase 14 D-10, this is used to smoke-test CRIT-02a and CRIT-02b
 * (root-level ErrorBoundary catches render exceptions).
 */
export function RouteCrasher(): never {
  throw new Error(
    'RouteCrasher: synthetischer Render-Crash zum Testen der ErrorBoundary-Kette (Phase 14 / D-10).',
  );
}

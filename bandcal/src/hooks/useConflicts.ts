import { useState, useEffect } from 'react';
import { api, ConflictInfo } from '@/lib/api';

/**
 * Debounced conflict check hook.
 *
 * Queries check_conflicts via the Tauri API with a 300ms debounce.
 * Triggers on date changes AND recipient changes (a new member can introduce
 * conflicts even without a date change).
 *
 * Returns an empty array while inputs are incomplete or during debounce — no
 * loading state is exposed per the locked design decision (non-critical UX).
 *
 * @param startAt  ISO datetime string (or null/empty when not yet filled in)
 * @param endAt    ISO datetime string (or null/empty when not yet filled in)
 * @param memberIds Array of member IDs to check (raw array stabilized internally)
 */
export function useConflicts(
  startAt: string | null,
  endAt: string | null,
  memberIds: number[],
): ConflictInfo[] {
  const [conflicts, setConflicts] = useState<ConflictInfo[]>([]);

  // Stabilize memberIds: a raw array reference always looks new to useEffect,
  // causing infinite re-renders. Sort + join produces a stable primitive key.
  const memberIdsKey = [...memberIds].sort((a, b) => a - b).join(',');

  useEffect(() => {
    // Guard: skip the API call when inputs are incomplete
    if (!startAt || !endAt || memberIds.length === 0) {
      setConflicts([]);
      return;
    }

    // BLOCK-07: last-request-wins. Cleanup (input change or unmount) marks the
    // in-flight request stale so a late answer/rejection cannot overwrite a newer result.
    let cancelled = false;

    const timer = setTimeout(() => {
      api
        .checkConflicts(startAt, endAt, memberIds)
        .then((result) => {
          if (!cancelled) setConflicts(result);
        })
        .catch(() => {
          if (!cancelled) setConflicts([]); // Non-critical — silent failure
        });
    }, 300);

    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [startAt, endAt, memberIdsKey]);

  return conflicts;
}

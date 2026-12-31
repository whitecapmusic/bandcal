import { expect } from 'vitest';
import { waitFor } from '@testing-library/react';

const FRAMES = 12;

/**
 * Wartet ein Neuladen samt der zwei Frames der Fokusprüfung ab. Gezählt werden echte
 * Durchläufe statt Millisekunden, sonst reicht die Zeit unter Last nicht.
 *
 * Nicht in `act`: Dort käme der React-Commit erst nach den Frames.
 */
export async function settleFrames(): Promise<void> {
  let done = false;
  void (async () => {
    for (let i = 0; i < FRAMES; i++) {
      await new Promise<void>((resolve) => requestAnimationFrame(() => setTimeout(resolve, 0)));
    }
    done = true;
  })();
  await waitFor(() => expect(done).toBe(true), { timeout: 15000 });
}

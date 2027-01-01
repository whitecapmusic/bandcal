import { expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import { Toaster } from '@/components/ui/sonner';
import { mockSettings } from '@/__tests__/fixtures/fixtures';

vi.mock('@/hooks/useSettings', () => ({ useSettings: () => ({ settings: mockSettings }) }));

// Screenreader lesen den Namen des Bereichs bei Alt+T vor, sonner nennt ihn sonst „Notifications“.
it('nennt den Meldungsbereich auf Deutsch', () => {
  render(<Toaster />);
  expect(screen.getByRole('region', { name: /^Meldungen/ })).toBeInTheDocument();
});

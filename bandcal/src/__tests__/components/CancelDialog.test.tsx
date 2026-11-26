import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react';
import { toast } from 'sonner';
import { CancelDialog } from '@/components/events/CancelDialog';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import type { SendProgress, SendResult } from '@/lib/api';

// MAIL-10 / MAIL-06: CancelDialog ignoriert send_progress fremder Termine und
// meldet keine "0/0 Absagen gesendet" mehr (UI-SPEC S4).

const mockSendEventCancel = vi.fn();
const mockListen = vi.fn();

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: unknown[]) => mockListen(...args) as Promise<() => void>,
}));

vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      sendEventCancel: (...args: unknown[]) => mockSendEventCancel(...args) as Promise<unknown>,
    },
  };
});

const EVENT = { ...mockEvent, id: 7 };

let progressHandler: ((ev: { payload: SendProgress }) => void) | null = null;
let resolveCancel: ((r: SendResult) => void) | null = null;

function emit(payload: Partial<SendProgress>) {
  act(() => {
    progressHandler?.({
      payload: { event_id: 7, current: 0, total: 0, member_name: '', success: true, ...payload },
    });
  });
}

async function renderAndStartCancel() {
  const onCancelled = vi.fn();
  render(<CancelDialog open onOpenChange={vi.fn()} event={EVENT} onCancelled={onCancelled} />);
  fireEvent.click(screen.getByRole('button', { name: 'Absagen und E-Mail senden' }));
  await waitFor(() => expect(progressHandler).not.toBeNull());
  return { onCancelled };
}

async function finishCancel(result: SendResult) {
  await act(async () => {
    resolveCancel?.(result);
    await Promise.resolve();
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  progressHandler = null;
  resolveCancel = null;
  mockListen.mockImplementation((_name: string, cb: typeof progressHandler) => {
    progressHandler = cb;
    return Promise.resolve(vi.fn());
  });
  mockSendEventCancel.mockImplementation(
    () =>
      new Promise<SendResult>((resolve) => {
        resolveCancel = resolve;
      }),
  );
});

describe('CancelDialog MAIL-10 event filter', () => {
  it('shows "Wird vorbereitet…" and ignores foreign-event progress', async () => {
    await renderAndStartCancel();
    expect(screen.getByText('Wird vorbereitet…')).toBeInTheDocument();
    expect(screen.queryByText(/0\/0 gesendet/)).not.toBeInTheDocument();

    emit({ event_id: 99, current: 2, total: 5, member_name: 'Fremd' });
    expect(screen.queryByText(/2\/5 gesendet/)).not.toBeInTheDocument();
    expect(screen.getByText('Wird vorbereitet…')).toBeInTheDocument();

    emit({ event_id: 7, current: 1, total: 2, member_name: 'Anna' });
    expect(screen.getByText(/1\/2 gesendet/)).toBeInTheDocument();

    await finishCancel({ succeeded: 2, failed: 0, skipped: 0, errors: [] });
  });
});

describe('CancelDialog 0/0 result (UI-SPEC S4)', () => {
  it('succeeded 0 and failed 0 -> info toast instead of "0/0 Absagen gesendet"', async () => {
    const { onCancelled } = await renderAndStartCancel();
    await finishCancel({ succeeded: 0, failed: 0, skipped: 2, errors: [] });
    expect(toast.info).toHaveBeenCalledWith('Termin abgesagt. Es war keine Absage-E-Mail nötig.', {
      duration: 4000,
    });
    expect(toast.success).not.toHaveBeenCalled();
    expect(onCancelled).toHaveBeenCalledTimes(1);
  });

  it('succeeded > 0 keeps the counter toast', async () => {
    await renderAndStartCancel();
    await finishCancel({ succeeded: 2, failed: 0, skipped: 0, errors: [] });
    expect(toast.success).toHaveBeenCalledWith('2/2 Absagen gesendet', { duration: 4000 });
    expect(toast.info).not.toHaveBeenCalled();
  });
});

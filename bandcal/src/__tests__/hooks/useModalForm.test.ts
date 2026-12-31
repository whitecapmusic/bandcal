import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { useModalForm } from '@/hooks/useModalForm';

// Mock showApiError to verify it gets called on failure
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

import { showApiError } from '@/lib/errors';

describe('useModalForm', () => {
  it('should initialize with saving=false and saveError=null', () => {
    // Arrange
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onSuccess = vi.fn();

    // Act
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Assert
    expect(result.current.saving).toBe(false);
    expect(result.current.saveError).toBeNull();
  });

  it('should set saving=true during submit and reset after', async () => {
    // Arrange
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert — saving should be false after completion
    expect(result.current.saving).toBe(false);
  });

  it('should call onSuccess after successful submit', async () => {
    // Arrange
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(onSuccess).toHaveBeenCalledOnce();
  });

  it('should set saveError on failed submit', async () => {
    // Arrange
    const onSubmit = vi.fn().mockRejectedValue('DB error');
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(result.current.saveError).toBe('DB error');
  });

  it('should call showApiError on failed submit', async () => {
    // Arrange
    vi.mocked(showApiError).mockClear();
    const onSubmit = vi.fn().mockRejectedValue('DB error');
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Termin speichern' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(showApiError).toHaveBeenCalledWith('DB error', 'Termin speichern');
  });

  it('should not call onSuccess on failed submit', async () => {
    // Arrange
    const onSubmit = vi.fn().mockRejectedValue(new Error('fail'));
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(onSuccess).not.toHaveBeenCalled();
  });
});

describe('useModalForm: submitWith (D-13)', () => {
  function setup(onSubmit: () => Promise<void | false>) {
    const onSuccess = vi.fn();
    const hook = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );
    return { ...hook, onSuccess };
  }

  /** Versprechen, das der Test von außen erfüllt. */
  function deferred() {
    let resolve!: () => void;
    const promise = new Promise<void>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  }

  beforeEach(() => {
    vi.mocked(showApiError).mockClear();
  });

  it('handleSubmit gibt ein übergebenes Klickereignis nicht weiter', async () => {
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const custom = vi.fn();
    const { result, onSuccess } = setup(onSubmit);
    const click = result.current.handleSubmit as (event: unknown) => Promise<void>;

    await act(async () => {
      await click({ onSuccess: custom });
    });

    expect(onSuccess).toHaveBeenCalledOnce();
    expect(custom).not.toHaveBeenCalled();
    expect(onSubmit).toHaveBeenCalledWith();
  });

  it('ohne Optionen: Ablauf wie handleSubmit, Rückgabe true', async () => {
    const { result, onSuccess } = setup(vi.fn().mockResolvedValue(undefined));
    let returned: boolean | undefined;

    await act(async () => {
      returned = await result.current.submitWith();
    });

    expect(returned).toBe(true);
    expect(onSuccess).toHaveBeenCalledOnce();
    expect(result.current.saving).toBe(false);
  });

  it('bei Fehler: Rückgabe false, Fehlertext und Meldung', async () => {
    const custom = vi.fn();
    const { result } = setup(vi.fn().mockRejectedValue(new Error('kaputt')));
    let returned: boolean | undefined;

    await act(async () => {
      returned = await result.current.submitWith({ onSuccess: custom });
    });

    expect(returned).toBe(false);
    expect(result.current.saveError).toBe('kaputt');
    expect(showApiError).toHaveBeenCalledOnce();
    expect(custom).not.toHaveBeenCalled();
    expect(result.current.saving).toBe(false);
  });

  it('eigenes onSuccess ersetzt das allgemeine, saving bleibt bis zu seinem Ende', async () => {
    const done = deferred();
    const custom = vi.fn(() => done.promise);
    const { result, onSuccess } = setup(vi.fn().mockResolvedValue(undefined));
    let pending!: Promise<boolean>;

    await act(async () => {
      pending = result.current.submitWith({ onSuccess: custom });
      await Promise.resolve();
    });

    expect(custom).toHaveBeenCalledOnce();
    expect(onSuccess).not.toHaveBeenCalled();
    expect(result.current.saving).toBe(true);

    await act(async () => {
      done.resolve();
      await pending;
    });

    expect(result.current.saving).toBe(false);
    await expect(pending).resolves.toBe(true);
  });

  it('onSubmit liefert false: still beendet', async () => {
    const custom = vi.fn();
    const { result, onSuccess } = setup(vi.fn().mockResolvedValue(false));
    let returned: boolean | undefined;

    await act(async () => {
      returned = await result.current.submitWith({ onSuccess: custom });
    });

    expect(returned).toBe(false);
    expect(custom).not.toHaveBeenCalled();
    expect(onSuccess).not.toHaveBeenCalled();
    expect(result.current.saveError).toBeNull();
    expect(showApiError).not.toHaveBeenCalled();
    expect(result.current.saving).toBe(false);
  });

  it.each([
    ['submitWith', 'submitWith'],
    ['handleSubmit', 'submitWith'],
    ['submitWith', 'handleSubmit'],
    ['handleSubmit', 'handleSubmit'],
  ] as const)('zweiter Aufruf (%s, dann %s) wird ignoriert', async (first, second) => {
    const done = deferred();
    const onSubmit = vi.fn(() => done.promise);
    const { result, onSuccess } = setup(onSubmit);
    let running!: Promise<unknown>;
    let ignored: unknown;

    await act(async () => {
      running = result.current[first]();
      ignored = await result.current[second]();
    });

    expect(onSubmit).toHaveBeenCalledOnce();
    expect(ignored).toBe(second === 'submitWith' ? false : undefined);
    expect(result.current.saving).toBe(true);

    await act(async () => {
      done.resolve();
      await running;
    });

    expect(onSuccess).toHaveBeenCalledOnce();
  });

  it('nach einem Fehler ist der nächste Aufruf wieder möglich', async () => {
    const onSubmit = vi.fn().mockRejectedValueOnce('einmal').mockResolvedValue(undefined);
    const { result, onSuccess } = setup(onSubmit);

    await act(async () => {
      await result.current.submitWith();
    });
    await act(async () => {
      await result.current.submitWith();
    });

    expect(onSubmit).toHaveBeenCalledTimes(2);
    expect(onSuccess).toHaveBeenCalledOnce();
  });
});

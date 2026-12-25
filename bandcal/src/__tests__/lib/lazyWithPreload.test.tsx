import { Suspense, type ComponentType } from 'react';
import { describe, it, expect, vi } from 'vitest';
import { render, screen } from '@testing-library/react';
import { lazyWithPreload } from '@/lib/lazyWithPreload';

function Page() {
  return <p>Seite geladen</p>;
}

function renderWithFallback(Component: ComponentType) {
  const onFallbackRender = vi.fn();
  function Fallback() {
    onFallbackRender();
    return <p>Fallback</p>;
  }
  render(
    <Suspense fallback={<Fallback />}>
      <Component />
    </Suspense>,
  );
  return onFallbackRender;
}

describe('lazyWithPreload', () => {
  it('zeigt die Komponente nach dem Vorladen, ohne den Fallback zu rendern', async () => {
    const Lazy = lazyWithPreload(() => Promise.resolve({ default: Page }));
    await Lazy.preload();

    const onFallbackRender = renderWithFallback(Lazy);

    expect(await screen.findByText('Seite geladen')).toBeInTheDocument();
    expect(onFallbackRender).toHaveBeenCalledTimes(0);
  });

  it('zeigt ohne Vorladen erst den Fallback, dann die Komponente', async () => {
    let resolve!: (module: { default: ComponentType }) => void;
    const Lazy = lazyWithPreload(
      () =>
        new Promise<{ default: ComponentType }>((res) => {
          resolve = res;
        }),
    );

    const onFallbackRender = renderWithFallback(Lazy);

    expect(screen.getByText('Fallback')).toBeInTheDocument();
    expect(screen.queryByText('Seite geladen')).not.toBeInTheDocument();
    expect(onFallbackRender).toHaveBeenCalled();

    resolve({ default: Page });

    expect(await screen.findByText('Seite geladen')).toBeInTheDocument();
  });

  it('lädt nach einem gescheiterten Vorladen beim Öffnen erneut', async () => {
    const factory = vi
      .fn<() => Promise<{ default: ComponentType }>>()
      .mockRejectedValueOnce(new Error('nicht ladbar'))
      .mockResolvedValue({ default: Page });
    const Lazy = lazyWithPreload(factory);
    await expect(Lazy.preload()).rejects.toThrow('nicht ladbar');

    renderWithFallback(Lazy);

    expect(await screen.findByText('Seite geladen')).toBeInTheDocument();
    expect(factory).toHaveBeenCalledTimes(2);
  });
});

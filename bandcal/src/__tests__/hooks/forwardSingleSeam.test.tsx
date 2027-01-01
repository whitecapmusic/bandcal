/**
 * D-25/D-30 Naht-Test: `handleForwardSingle` füttert den echten `useEventForm`, geprüft wird
 * an der IPC-Grenze mit dem echten `api`.
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import React from 'react';
import { renderHook, act, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { mockIPC } from '@tauri-apps/api/mocks';
import { useEventForm } from '@/hooks/useEventForm';
import { useEventsPage } from '@/hooks/useEventsPage';
import { SettingsProvider } from '@/hooks/useSettings';
import { mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { ICloudEvent } from '@/lib/api';

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false }),
}));

const created = vi.fn();

function wrapper({ children }: { children: React.ReactNode }) {
  return React.createElement(
    MemoryRouter,
    null,
    React.createElement(SettingsProvider, null, children),
  );
}

function icloudEvent(startAt: string, endAt: string, allDay: number): ICloudEvent {
  return {
    id: 42,
    uid: 'ic-42',
    etag: 'etag-1',
    href: null,
    title: 'Festival',
    startAt,
    endAt,
    location: 'Wiese',
    description: null,
    allDay,
    rawIcs: null,
    lastSyncedAt: '2026-05-01T10:00:00.000Z',
    createdAt: '2026-05-01T10:00:00.000Z',
    forwardedEventId: null,
  };
}

/** Wie in der App: die Seite öffnet, das Formular bekommt ihre Vorbelegung und speichert. */
async function forwardAndSave(source: ICloudEvent) {
  const { result } = renderHook(
    () => {
      const page = useEventsPage();
      const form = useEventForm({
        open: page.modalOpen,
        onOpenChange: page.handleModalOpenChange,
        onSaved: () => {},
        event: page.editEvent,
        eventMemberIds: undefined,
        initialDate: page.modalInitialDate,
        prefill: page.modalPrefill,
      });
      return { page, form };
    },
    { wrapper },
  );
  act(() => {
    result.current.page.handleForwardSingle(source);
  });
  await waitFor(() => {
    expect(result.current.form.recipientIds).toEqual([mockMember.id]);
  });
  act(() => {
    result.current.form.setEventType('Gig');
  });
  await act(async () => {
    await result.current.form.handleSave();
  });
  expect(result.current.form.saveError).toBeNull();
  expect(created).toHaveBeenCalledTimes(1);
}

/** Was bei `create_event_from_icloud` ankommen muss, mit den Argumentnamen des Commands. */
function expectedArgs(source: ICloudEvent, allDay: boolean) {
  return {
    icloudEventId: 42,
    title: 'Festival',
    startAt: source.startAt,
    endAt: source.endAt,
    location: 'Wiese',
    description: null,
    managerNotes: null,
    allDay,
    eventType: 'Gig',
    recipientIds: [mockMember.id],
    expectedSource: {
      title: 'Festival',
      startAt: source.startAt,
      endAt: source.endAt,
      location: 'Wiese',
      description: null,
      allDay: source.allDay,
    },
  };
}

describe('Einzel-Weiterleiten bis zur IPC-Grenze', () => {
  beforeEach(() => {
    created.mockReset();
    mockIPC((cmd, args) => {
      switch (cmd) {
        case 'create_event_from_icloud':
          created(args);
          return { kind: 'created', id: 1, skippedMemberIds: [] };
        case 'get_settings':
          return mockSettings;
        case 'list_members':
          return [mockMember];
        case 'get_event_members_batch':
        case 'get_send_statuses_batch':
          return {};
        default:
          return [];
      }
    });
  });

  it.each([
    ['über drei Tage', '2026-06-06T00:00:00.000Z', '2026-06-08T23:59:59.000Z'],
    ['an einem Tag', '2026-06-06T00:00:00.000Z', '2026-06-06T23:59:59.000Z'],
  ])('ganztägig %s bleibt ganztägig, mit demselben Ende (D-30)', async (_, startAt, endAt) => {
    const source = icloudEvent(startAt, endAt, 1);

    await forwardAndSave(source);

    expect(created).toHaveBeenCalledWith(expectedArgs(source, true));
  });

  it('ein Termin mit Uhrzeit behält seine Zeiten', async () => {
    const source = icloudEvent('2026-06-06T20:00:00.000Z', '2026-06-06T23:00:00.000Z', 0);

    await forwardAndSave(source);

    expect(created).toHaveBeenCalledWith(expectedArgs(source, false));
  });
});

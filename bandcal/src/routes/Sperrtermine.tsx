import { useCallback } from 'react';
import { Plus, RefreshCw, CalendarDays, LayoutGrid } from 'lucide-react';
import { format } from 'date-fns';
import { de } from 'date-fns/locale';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import { ResizablePanelGroup, ResizablePanel, ResizableHandle } from '@/components/ui/resizable';
import { BlockerCalendar } from '@/components/blockers/BlockerCalendar';
import { MemberLegend } from '@/components/blockers/MemberLegend';
import { BlockerList } from '@/components/blockers/BlockerList';
import { BlockerModal } from '@/components/blockers/BlockerModal';
import { BlockerDetailPopup } from '@/components/blockers/BlockerDetailPopup';
import { AvailabilityMatrix } from '@/components/blockers/AvailabilityMatrix';
import { ListSkeleton } from '@/components/ListSkeleton';
import { cn } from '@/lib/utils';
import { useSperrterminePage } from '@/hooks/useSperrterminePage';

export default function Sperrtermine() {
  const page = useSperrterminePage();
  // PERF-04: stabile Identitaet, damit memo(BlockerList) beim Monatswechsel nicht neu rendert.
  const { loadData, handleRetryLoad } = page;
  const handleListDeleted = useCallback(() => void loadData(), [loadData]);
  const handleListRetry = useCallback(() => void handleRetryLoad(), [handleRetryLoad]);

  return (
    <div className="flex flex-col h-full overflow-hidden">
      {/* Page header */}
      <div className="flex items-center justify-between px-6 py-4 border-b border-border shrink-0">
        <div className="flex items-center gap-3">
          <h1 className="text-2xl font-bold">Sperrtermine</h1>

          {/* View mode toggle (segmented control) */}
          <div className="flex items-center rounded-md border border-border bg-muted p-0.5 gap-0.5">
            <button
              type="button"
              onClick={() => page.setViewMode('calendar')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded text-sm font-medium transition-colors',
                page.viewMode === 'calendar'
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <CalendarDays size={14} />
              Kalender
            </button>
            <button
              type="button"
              onClick={() => page.setViewMode('matrix')}
              className={cn(
                'inline-flex items-center gap-1.5 px-3 py-1.5 rounded text-sm font-medium transition-colors',
                page.viewMode === 'matrix'
                  ? 'bg-background text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              <LayoutGrid size={14} />
              Matrix
            </button>
          </div>
        </div>

        <button
          ref={page.newBlockerButtonRef}
          type="button"
          onClick={page.handleNewBlocker}
          className="inline-flex items-center gap-2 px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
        >
          <Plus size={16} />
          Blocker hinzufügen
        </button>
      </div>

      {/* Load error, first load and empty state */}
      {page.loadFailed ? (
        <div className="flex-1 flex flex-col items-center justify-center gap-4 text-muted-foreground">
          <p role="alert" className="text-base">
            Sperrtermine konnten nicht geladen werden.
          </p>
          <button
            type="button"
            onClick={() => void page.handleRetryLoad()}
            className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
          >
            <RefreshCw size={16} />
            Erneut versuchen
          </button>
        </div>
      ) : page.loading ? (
        <div className="flex-1 overflow-hidden p-6">
          <ListSkeleton label="Sperrtermine werden geladen" />
        </div>
      ) : page.isEmpty ? (
        <div className="flex-1 flex flex-col items-center justify-center gap-4 text-muted-foreground">
          <p className="text-base">
            Noch keine Sperrtermine. Feeds synchen, um Blocker zu importieren.
          </p>
          <button
            type="button"
            onClick={() => void page.triggerFullSync()}
            className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors"
          >
            <RefreshCw size={16} />
            Feeds synchen
          </button>
          <button
            type="button"
            onClick={page.handleNewBlocker}
            className="inline-flex items-center gap-2 px-5 py-2.5 rounded-md border border-border text-foreground text-sm font-medium hover:bg-muted transition-colors"
          >
            <Plus size={16} />
            Sperrtermin anlegen
          </button>
        </div>
      ) : page.viewMode === 'calendar' ? (
        /* Calendar view: existing split-pane layout */
        <ResizablePanelGroup orientation="horizontal" className="flex-1 min-h-0">
          {/* Left panel: Calendar + Legend */}
          <ResizablePanel defaultSize={60} minSize={40}>
            <div className="flex flex-col h-full overflow-hidden">
              <div className="flex-1 min-h-0 p-3 overflow-hidden">
                <BlockerCalendar
                  blockers={page.allBlockers}
                  members={page.activeMembers}
                  bandEvents={page.bandEvents}
                  memberColorMap={page.memberColorMap}
                  visibleMembers={page.visibleMembers}
                  currentMonth={page.currentMonth}
                  onPrevMonth={page.handlePrevMonth}
                  onNextMonth={page.handleNextMonth}
                  onToday={page.handleToday}
                  onBlockerClick={page.handleBlockerClick}
                  onDayClick={page.handleCalendarDayClick}
                  className="h-full"
                />
              </div>
              {/* Member legend below calendar */}
              <div className="border-t border-border px-3 pb-2 shrink-0">
                <MemberLegend
                  members={page.activeMembers}
                  memberColorMap={page.memberColorMap}
                  visibleMembers={page.visibleMembers}
                  onToggle={page.handleToggleMember}
                />
              </div>
            </div>
          </ResizablePanel>

          <ResizableHandle withHandle />

          {/* Right panel: Blocker list */}
          <ResizablePanel defaultSize={40} minSize={25}>
            <BlockerList
              ref={page.listRef}
              blockers={page.blockers}
              members={page.members}
              memberColorMap={page.memberColorMap}
              memberFilter={page.memberFilter}
              onMemberFilterChange={page.setMemberFilter}
              includePast={page.includePast}
              onIncludePastChange={page.setIncludePast}
              onEdit={page.handleListEdit}
              onDeleted={handleListDeleted}
              onRetryLoad={page.lastLoadFailed ? handleListRetry : undefined}
            />
          </ResizablePanel>
        </ResizablePanelGroup>
      ) : (
        /* Matrix view: full-width availability matrix */
        <div className="flex-1 flex flex-col min-h-0 overflow-hidden">
          {/* Matrix toolbar: month nav + filters */}
          <div className="flex flex-wrap items-center gap-3 px-4 py-2 border-b border-border shrink-0">
            {/* Month navigation */}
            <div className="flex items-center gap-1">
              <button
                type="button"
                onClick={page.handlePrevMonth}
                className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
                aria-label="Vorheriger Monat"
              >
                <ChevronLeft size={16} />
              </button>
              <span className="text-sm font-semibold capitalize min-w-[110px] text-center">
                {format(page.currentMonth, 'MMMM yyyy', { locale: de })}
              </span>
              <button
                type="button"
                onClick={page.handleNextMonth}
                className="p-1.5 rounded hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground"
                aria-label="Nächster Monat"
              >
                <ChevronRight size={16} />
              </button>
              <button
                type="button"
                onClick={page.handleToday}
                className="px-2 py-0.5 text-xs rounded border border-border hover:bg-accent transition-colors text-muted-foreground hover:text-accent-foreground ml-1"
              >
                Heute
              </button>
            </div>

            {/* Separator */}
            <div className="h-5 w-px bg-border" />

            {/* Role filter */}
            <div className="flex items-center gap-1.5">
              <label
                htmlFor="matrix-role-filter"
                className="text-xs text-muted-foreground font-medium"
              >
                Rolle:
              </label>
              <select
                id="matrix-role-filter"
                value={page.matrixRoleFilter}
                onChange={(e) => page.setMatrixRoleFilter(e.target.value)}
                className="h-7 text-xs rounded border border-input bg-background px-2 focus:outline-none focus:ring-1 focus:ring-ring"
              >
                <option value="">Alle</option>
                {page.uniqueRoles.map((r) => (
                  <option key={r} value={r}>
                    {r}
                  </option>
                ))}
              </select>
            </div>

            {/* Tag filter */}
            {page.uniqueTags.length > 0 && (
              <div className="flex items-center gap-1.5">
                <label
                  htmlFor="matrix-tag-filter"
                  className="text-xs text-muted-foreground font-medium"
                >
                  Tag:
                </label>
                <select
                  id="matrix-tag-filter"
                  value={page.matrixTagFilter}
                  onChange={(e) => page.setMatrixTagFilter(e.target.value)}
                  className="h-7 text-xs rounded border border-input bg-background px-2 focus:outline-none focus:ring-1 focus:ring-ring"
                >
                  <option value="">Alle</option>
                  {page.uniqueTags.map((t) => (
                    <option key={t} value={t}>
                      {t}
                    </option>
                  ))}
                </select>
              </div>
            )}

            {/* Separator */}
            <div className="h-5 w-px bg-border" />

            {/* Show inactive toggle */}
            <label className="flex items-center gap-1.5 text-xs text-muted-foreground cursor-pointer select-none">
              <input
                type="checkbox"
                checked={page.showInactiveMembers}
                onChange={(e) => page.setShowInactiveMembers(e.target.checked)}
                className="rounded"
                style={{ accentColor: 'hsl(var(--primary))' }}
              />
              Deaktivierte anzeigen
            </label>
          </div>

          {/* Matrix content (scrollable) */}
          <div className="flex-1 overflow-auto p-3">
            <AvailabilityMatrix
              members={page.members}
              blockers={page.allBlockers}
              currentMonth={page.currentMonth}
              onBlockerClick={page.handleBlockerClick}
              onDayClick={page.handleMatrixDayClick}
              roleFilter={page.matrixRoleFilter || undefined}
              tagFilter={page.matrixTagFilter || undefined}
              showInactive={page.showInactiveMembers}
            />
          </div>
        </div>
      )}

      {/* Detail popup (shared between views) */}
      <BlockerDetailPopup
        key={page.popupInstance}
        blocker={page.popupBlocker}
        memberName={page.popupBlocker ? page.memberName(page.popupBlocker.member_id) : ''}
        memberColor={
          page.popupBlocker
            ? (page.memberColorMap[page.popupBlocker.member_id] ?? '#6B7280')
            : '#6B7280'
        }
        anchorEl={page.popupAnchor}
        onClose={page.handlePopupClose}
        onEdit={page.handlePopupEdit}
        onDelete={page.handlePopupDelete}
        openedByKeyboard={page.popupByKeyboard}
        returnFocusTo={page.getReturnTarget}
        siblingPosition={page.popupPosition}
        onShowNext={page.handleShowNext}
      />

      {/* Create/Edit modal */}
      <BlockerModal
        open={page.modalOpen}
        onOpenChange={page.handleModalOpenChange}
        editBlocker={page.editBlocker}
        initialDate={page.modalInitialDate}
        members={page.activeMembers}
        onSaved={page.handleModalSaved}
        returnFocusFallback={page.getModalReturnTarget}
        prefilledMemberId={page.modalPrefilledMemberId}
      />
    </div>
  );
}

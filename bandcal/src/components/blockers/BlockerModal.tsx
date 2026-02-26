import { Dialog } from 'radix-ui';
import { X } from 'lucide-react';
import { Input } from '@/components/ui/input';
import { DatePickerPopover } from '@/components/events/DatePickerPopover';
import { cn } from '@/lib/utils';
import { useBlockerForm, type UseBlockerFormParams } from '@/hooks/useBlockerForm';

type BlockerModalProps = UseBlockerFormParams;

export function BlockerModal(props: BlockerModalProps) {
  const { open, onOpenChange } = props;
  const form = useBlockerForm(props);

  return (
    <Dialog.Root open={open} onOpenChange={onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
        <Dialog.Content
          aria-describedby={undefined}
          className={cn(
            'fixed left-1/2 top-1/2 z-50 -translate-x-1/2 -translate-y-1/2',
            'w-[560px] max-w-[95vw] max-h-[90vh] overflow-y-auto',
            'rounded-lg border border-border bg-card shadow-xl',
            'data-[state=open]:animate-in data-[state=closed]:animate-out',
            'data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0',
            'data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
          )}
        >
          {/* Mint top border */}
          <div className="h-1 rounded-tl-lg rounded-tr-lg bg-primary" />

          <Dialog.Description className="sr-only">
            {form.isEdit ? 'Blocker bearbeiten Formular' : 'Neuen Blocker erstellen Formular'}
          </Dialog.Description>

          {/* Header */}
          <div className="flex items-center justify-between px-6 pt-5 pb-4 border-b border-border">
            <Dialog.Title className="text-lg font-semibold">
              {form.isEdit ? 'Blocker bearbeiten' : 'Neuer Blocker'}
            </Dialog.Title>
            <Dialog.Close asChild>
              <button
                type="button"
                className="p-1.5 rounded-md hover:bg-muted transition-colors text-muted-foreground"
                aria-label="Schließen"
              >
                <X size={16} />
              </button>
            </Dialog.Close>
          </div>

          {/* Body */}
          <div className="px-6 py-5 space-y-5">
            {/* Title */}
            <div className="space-y-1.5">
              <label htmlFor="blocker-title" className="text-sm font-medium">
                Titel <span className="text-destructive">*</span>
              </label>
              <Input
                id="blocker-title"
                value={form.title}
                onChange={(e) => {
                  form.setTitle(e.target.value);
                  if (form.titleError) form.setTitleError(null);
                }}
                placeholder="z.B. Urlaub, Krankheit..."
                aria-invalid={!!form.titleError}
              />
              {form.titleError && <p className="text-xs text-destructive">{form.titleError}</p>}
            </div>

            {/* Note */}
            <div className="space-y-1.5">
              <label htmlFor="blocker-note" className="text-sm font-medium">
                Notiz <span className="text-muted-foreground text-xs font-normal">(optional)</span>
              </label>
              <textarea
                id="blocker-note"
                value={form.note}
                onChange={(e) => form.setNote(e.target.value)}
                rows={2}
                placeholder="Optionale Anmerkung..."
                className="w-full rounded-md border border-input bg-transparent px-3 py-2 text-sm placeholder:text-muted-foreground focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] resize-none"
              />
            </div>

            {/* Members (create mode only) */}
            {!form.isEdit && (
              <div className="space-y-1.5">
                <div className="flex items-center justify-between">
                  <span className="text-sm font-medium">
                    Mitglieder <span className="text-destructive">*</span>
                  </span>
                  <div className="flex gap-1.5">
                    <button
                      type="button"
                      onClick={form.handleSelectAll}
                      className="text-xs text-muted-foreground hover:text-foreground transition-colors"
                    >
                      Alle
                    </button>
                    <span className="text-muted-foreground/40">|</span>
                    <button
                      type="button"
                      onClick={form.handleDeselectAll}
                      className="text-xs text-muted-foreground hover:text-foreground transition-colors"
                    >
                      Keine
                    </button>
                  </div>
                </div>
                <div className="grid grid-cols-2 gap-1.5 max-h-36 overflow-y-auto pr-1">
                  {form.members.map((member) => {
                    const isSelected = form.selectedMemberIds.includes(member.id);
                    return (
                      <label
                        key={member.id}
                        className={cn(
                          'flex items-center gap-2 px-3 py-2 rounded-md border cursor-pointer transition-colors text-sm',
                          isSelected
                            ? 'border-primary bg-primary/10 text-foreground'
                            : 'border-border hover:bg-accent/50',
                        )}
                      >
                        <input
                          type="checkbox"
                          checked={isSelected}
                          onChange={() => form.toggleMember(member.id)}
                          className="sr-only"
                        />
                        <span className="truncate">{member.name}</span>
                      </label>
                    );
                  })}
                </div>
                {form.memberError && <p className="text-xs text-destructive">{form.memberError}</p>}
              </div>
            )}

            {/* Edit mode: show member name (read-only) */}
            {form.isEdit && form.editBlocker && (
              <div className="space-y-1.5">
                <span className="text-sm font-medium">Mitglied</span>
                <p className="text-sm text-muted-foreground">
                  {form.members.find((m) => m.id === form.editBlocker!.member_id)?.name ??
                    'Unbekannt'}
                  <span className="text-xs ml-2">(nicht änderbar)</span>
                </p>
              </div>
            )}

            {/* Ganztaegig toggle */}
            <div className="flex items-center gap-3">
              <button
                type="button"
                role="switch"
                aria-checked={form.allDay}
                aria-label="Ganztaegig"
                onClick={() => form.setAllDay(!form.allDay)}
                className={cn(
                  'relative inline-flex h-5 w-9 items-center rounded-full transition-colors focus:outline-none focus:ring-2 focus:ring-ring focus:ring-offset-1',
                  form.allDay ? 'bg-primary' : 'bg-muted',
                )}
              >
                <span
                  className={cn(
                    'inline-block h-3.5 w-3.5 transform rounded-full bg-white transition-transform',
                    form.allDay ? 'translate-x-4' : 'translate-x-0.5',
                  )}
                />
              </button>
              <span className="text-sm font-medium">Ganztägig</span>
            </div>

            {/* Date fields */}
            <div className="grid grid-cols-2 gap-4">
              {/* Start */}
              <div className="space-y-1.5">
                <span className="text-sm font-medium">Beginn</span>
                <DatePickerPopover
                  value={form.startDate}
                  onChange={(d) => {
                    form.setStartDate(d);
                    if (!form.endDate || (d && d > form.endDate)) form.setEndDate(d);
                  }}
                  placeholder="Startdatum"
                  ariaLabel="Startdatum"
                />
                {!form.allDay && (
                  <input
                    type="time"
                    value={form.startTime}
                    onChange={(e) => form.setStartTime(e.target.value)}
                    aria-label="Startzeit"
                    className="w-full h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                  />
                )}
              </div>

              {/* End */}
              <div className="space-y-1.5">
                <span className="text-sm font-medium">Ende</span>
                <DatePickerPopover
                  value={form.endDate}
                  onChange={form.setEndDate}
                  placeholder="Enddatum"
                  ariaLabel="Enddatum"
                />
                {!form.allDay && (
                  <input
                    type="time"
                    value={form.endTime}
                    onChange={(e) => form.setEndTime(e.target.value)}
                    aria-label="Endzeit"
                    className="w-full h-9 px-2 rounded-md border border-input bg-transparent text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px] [color-scheme:dark]"
                  />
                )}
              </div>
            </div>

            {/* Recurrence (create mode only) */}
            {!form.isEdit && (
              <div className="space-y-3">
                <div className="space-y-1.5">
                  <span className="text-sm font-medium">Wiederholung</span>
                  <select
                    value={form.recurrencePattern}
                    onChange={(e) =>
                      form.setRecurrencePattern(e.target.value as '' | 'Weekly' | 'Monthly')
                    }
                    aria-label="Wiederholung"
                    className="w-full h-9 rounded-md border border-input bg-background px-3 text-sm focus:outline-none focus:ring-1 focus:ring-ring"
                  >
                    <option value="">Keine</option>
                    <option value="Weekly">Wöchentlich</option>
                    <option value="Monthly">Monatlich</option>
                  </select>
                </div>

                {form.recurrencePattern && (
                  <div className="space-y-2 pl-3 border-l-2 border-border">
                    <span className="text-xs font-medium text-muted-foreground">Endet</span>
                    <div className="flex items-center gap-3">
                      <label className="flex items-center gap-1.5 text-sm cursor-pointer">
                        <input
                          type="radio"
                          name="rec-end"
                          checked={form.recurrenceEndType === 'count'}
                          onChange={() => form.setRecurrenceEndType('count')}
                          style={{ accentColor: 'hsl(var(--primary))' }}
                        />
                        Anzahl
                      </label>
                      <label className="flex items-center gap-1.5 text-sm cursor-pointer">
                        <input
                          type="radio"
                          name="rec-end"
                          checked={form.recurrenceEndType === 'date'}
                          onChange={() => form.setRecurrenceEndType('date')}
                          style={{ accentColor: 'hsl(var(--primary))' }}
                        />
                        Bis Datum
                      </label>
                    </div>

                    {form.recurrenceEndType === 'count' ? (
                      <div className="flex items-center gap-2">
                        <input
                          type="number"
                          min={2}
                          max={52}
                          value={form.recurrenceCount}
                          onChange={(e) => form.setRecurrenceCount(Number(e.target.value))}
                          aria-label="Anzahl Wiederholungen"
                          className="w-20 h-8 rounded-md border border-input bg-transparent px-2 text-sm focus:outline-none focus:border-ring focus:ring-ring/50 focus:ring-[3px]"
                        />
                        <span className="text-sm text-muted-foreground">Wiederholungen</span>
                      </div>
                    ) : (
                      <DatePickerPopover
                        value={form.recurrenceEndDate}
                        onChange={form.setRecurrenceEndDate}
                        placeholder="Enddatum der Serie"
                        ariaLabel="Bis-Datum"
                      />
                    )}
                  </div>
                )}
              </div>
            )}

            {/* Save error */}
            {form.saveError && (
              <p className="text-sm text-destructive rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2">
                {form.saveError}
              </p>
            )}
          </div>

          {/* Footer */}
          <div className="px-6 pb-6 pt-4 border-t border-border flex items-center justify-end gap-2">
            <Dialog.Close asChild>
              <button
                type="button"
                className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
              >
                Abbrechen
              </button>
            </Dialog.Close>
            <button
              type="button"
              onClick={() => void form.handleSave()}
              disabled={form.saving}
              className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
            >
              {form.saving ? 'Speichern...' : 'Speichern'}
            </button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

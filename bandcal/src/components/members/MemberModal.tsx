import { useState, useEffect, useCallback } from 'react';
import { Dialog, AlertDialog } from 'radix-ui';
import { X, Check } from 'lucide-react';
import { api, type Member, type MemberFeed, parseTags } from '@/lib/api';
import { Input } from '@/components/ui/input';
import { TagsInput } from './TagsInput';
import { FeedChipList } from './FeedChipList';
import { RoleBadge } from './RoleBadge';
import { cn } from '@/lib/utils';
import { showApiError } from '@/lib/errors';
import { useReturnFocus } from '@/hooks/useReturnFocus';

type Role = 'Manager' | 'Musiker' | 'Crew';
const ROLES: Role[] = ['Manager', 'Musiker', 'Crew'];

interface FormErrors {
  name?: string;
  email?: string;
  role?: string;
}

interface MemberModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  member?: Member;
  feeds: MemberFeed[];
  onSaved: () => void;
  /** Fokus-Ziel nach dem Schließen, falls der Öffner nicht mehr existiert. */
  returnFocusFallback?: () => HTMLElement | null;
}

function validateEmail(email: string): boolean {
  return /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email);
}

export function MemberModal({
  open,
  onOpenChange,
  member,
  feeds,
  onSaved,
  returnFocusFallback,
}: MemberModalProps) {
  const isEdit = !!member;
  const returnFocus = useReturnFocus(returnFocusFallback);
  // Beim „Abbrechen“ im Verwerfen-Dialog landet der Fokus sonst auf body.
  const returnDiscardFocus = useReturnFocus();

  // Form state
  const [name, setName] = useState('');
  const [email, setEmail] = useState('');
  const [role, setRole] = useState<Role>('Musiker');
  const [instrument, setInstrument] = useState('');
  const [tags, setTags] = useState<string[]>([]);
  const [errors, setErrors] = useState<FormErrors>({});
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  // Unsaved changes confirmation dialog
  const [discardOpen, setDiscardOpen] = useState(false);

  // Current member feeds (refreshed after feed operations)
  const [currentFeeds, setCurrentFeeds] = useState<MemberFeed[]>(feeds);

  // Sync feeds from prop when modal opens
  useEffect(() => {
    setCurrentFeeds(feeds);
  }, [feeds, open]);

  // Reset form when modal opens/closes or member changes
  useEffect(() => {
    if (open) {
      if (member) {
        setName(member.name);
        setEmail(member.email);
        setRole(member.role);
        setInstrument(member.instrument ?? '');
        setTags(parseTags(member.tags));
      } else {
        setName('');
        setEmail('');
        setRole('Musiker');
        setInstrument('');
        setTags([]);
      }
      setErrors({});
      setDirty(false);
      setSaveError(null);
    }
  }, [open, member]);

  function markDirty() {
    if (!dirty) setDirty(true);
  }

  function validateAll(): FormErrors {
    const errs: FormErrors = {};
    if (!name.trim()) errs.name = 'Pflichtfeld';
    if (!email.trim()) {
      errs.email = 'Pflichtfeld';
    } else if (!validateEmail(email.trim())) {
      errs.email = 'Ungültige E-Mail-Adresse';
    }
    if (!role) errs.role = 'Pflichtfeld';
    return errs;
  }

  async function handleSave() {
    const errs = validateAll();
    if (Object.keys(errs).length > 0) {
      setErrors(errs);
      return;
    }

    setSaving(true);
    setSaveError(null);
    try {
      const tagsJson = tags.length > 0 ? JSON.stringify(tags) : undefined;
      const instrumentVal = instrument.trim() || undefined;

      if (isEdit && member) {
        await api.updateMember(member.id, name.trim(), email.trim(), role, instrumentVal, tagsJson);
      } else {
        await api.createMember(name.trim(), email.trim(), role, instrumentVal, tagsJson);
      }
      setDirty(false);
      onSaved();
      onOpenChange(false);
    } catch (err) {
      setSaveError(typeof err === 'string' ? err : 'Speichern fehlgeschlagen');
      showApiError(err, 'Mitglied konnte nicht gespeichert werden');
    } finally {
      setSaving(false);
    }
  }

  const handleRequestClose = useCallback(
    (open: boolean) => {
      if (!open && dirty) {
        // Show confirmation dialog instead of closing
        setDiscardOpen(true);
      } else {
        onOpenChange(open);
      }
    },
    [dirty, onOpenChange],
  );

  function handleDiscard() {
    setDiscardOpen(false);
    setDirty(false);
    onOpenChange(false);
  }

  async function handleFeedsChanged() {
    if (!member) return;
    try {
      const updated = await api.listMemberFeeds(member.id);
      setCurrentFeeds(updated);
    } catch (err) {
      showApiError(err, 'Feeds konnten nicht aktualisiert werden');
    }
  }

  return (
    <>
      <Dialog.Root open={open} onOpenChange={handleRequestClose}>
        <Dialog.Portal>
          <Dialog.Overlay className="fixed inset-0 z-50 bg-black/50 data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0" />
          <Dialog.Content
            {...returnFocus}
            aria-describedby={undefined}
            className={cn(
              'fixed left-1/2 top-1/2 z-50 -translate-x-1/2 -translate-y-1/2',
              'w-[600px] max-h-[85vh] overflow-y-auto',
              'rounded-lg border border-border bg-card shadow-xl',
              'data-[state=open]:animate-in data-[state=closed]:animate-out',
              'data-[state=closed]:fade-out-0 data-[state=open]:fade-in-0',
              'data-[state=closed]:zoom-out-95 data-[state=open]:zoom-in-95',
            )}
          >
            {/* Header */}
            <div className="flex items-center justify-between px-6 pt-6 pb-4 border-b border-border sticky top-0 bg-card z-10">
              <Dialog.Title className="text-lg font-semibold">
                {isEdit ? 'Mitglied bearbeiten' : 'Mitglied hinzufügen'}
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

            {/* Form body */}
            <div className="px-6 py-5 space-y-6">
              {/* Section: Kontakt */}
              <fieldset className="space-y-4">
                <legend className="text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-3">
                  Kontakt
                </legend>

                <div className="space-y-1.5">
                  <label htmlFor="modal-name" className="text-sm font-medium">
                    Name <span className="text-destructive">*</span>
                  </label>
                  <Input
                    id="modal-name"
                    value={name}
                    onChange={(e) => {
                      setName(e.target.value);
                      markDirty();
                      if (errors.name) setErrors((prev) => ({ ...prev, name: undefined }));
                    }}
                    onBlur={() => {
                      if (!name.trim()) setErrors((prev) => ({ ...prev, name: 'Pflichtfeld' }));
                    }}
                    placeholder="Vollständiger Name"
                    aria-invalid={!!errors.name}
                    aria-describedby={errors.name ? 'modal-name-error' : undefined}
                  />
                  {errors.name && (
                    <p id="modal-name-error" className="text-xs text-destructive">
                      {errors.name}
                    </p>
                  )}
                </div>

                <div className="space-y-1.5">
                  <label htmlFor="modal-email" className="text-sm font-medium">
                    E-Mail <span className="text-destructive">*</span>
                  </label>
                  <Input
                    id="modal-email"
                    type="email"
                    value={email}
                    onChange={(e) => {
                      setEmail(e.target.value);
                      markDirty();
                      if (errors.email) setErrors((prev) => ({ ...prev, email: undefined }));
                    }}
                    onBlur={() => {
                      if (!email.trim()) {
                        setErrors((prev) => ({ ...prev, email: 'Pflichtfeld' }));
                      } else if (!validateEmail(email.trim())) {
                        setErrors((prev) => ({ ...prev, email: 'Ungültige E-Mail-Adresse' }));
                      }
                    }}
                    placeholder="name@beispiel.de"
                    aria-invalid={!!errors.email}
                    aria-describedby={errors.email ? 'modal-email-error' : undefined}
                  />
                  {errors.email && (
                    <p id="modal-email-error" className="text-xs text-destructive">
                      {errors.email}
                    </p>
                  )}
                </div>
              </fieldset>

              {/* Section: Band */}
              <fieldset className="space-y-4">
                <legend className="text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-3">
                  Band
                </legend>

                {/* Role segmented control */}
                <div className="space-y-1.5">
                  <span id="modal-role-label" className="text-sm font-medium">
                    Rolle <span className="text-destructive">*</span>
                  </span>
                  <div
                    role="group"
                    aria-labelledby="modal-role-label"
                    aria-describedby={errors.role ? 'modal-role-error' : undefined}
                    className="flex gap-2"
                  >
                    {ROLES.map((r) => (
                      <button
                        key={r}
                        type="button"
                        onClick={() => {
                          setRole(r);
                          markDirty();
                          if (errors.role) setErrors((prev) => ({ ...prev, role: undefined }));
                        }}
                        aria-pressed={role === r}
                        className={cn(
                          'flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 rounded-md border-2 text-sm font-medium transition-all',
                          role === r
                            ? 'border-primary ring-1 ring-primary/50'
                            : 'border-border hover:border-muted-foreground/50 bg-transparent text-muted-foreground',
                        )}
                      >
                        {role === r && <Check size={14} aria-hidden="true" className="shrink-0" />}
                        <RoleBadge role={r} />
                      </button>
                    ))}
                  </div>
                  {errors.role && (
                    <p id="modal-role-error" className="text-xs text-destructive">
                      {errors.role}
                    </p>
                  )}
                </div>

                <div className="space-y-1.5">
                  <label htmlFor="modal-instrument" className="text-sm font-medium">
                    Instrument
                  </label>
                  <Input
                    id="modal-instrument"
                    value={instrument}
                    onChange={(e) => {
                      setInstrument(e.target.value);
                      markDirty();
                    }}
                    placeholder="z.B. Gitarre, Schlagzeug"
                  />
                </div>

                <div className="space-y-1.5">
                  <span className="text-sm font-medium">Tags</span>
                  <TagsInput
                    value={tags}
                    onChange={(newTags) => {
                      setTags(newTags);
                      markDirty();
                    }}
                    ariaLabel="Tags"
                  />
                </div>
              </fieldset>

              {/* Section: Kalender */}
              <fieldset className="space-y-4">
                <legend className="text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-3">
                  Kalender
                </legend>
                <FeedChipList
                  memberId={isEdit ? (member?.id ?? null) : null}
                  feeds={currentFeeds}
                  onFeedsChanged={handleFeedsChanged}
                />
              </fieldset>

              {/* Save error */}
              {saveError && (
                <p className="text-sm text-destructive rounded-md border border-destructive/30 bg-destructive/10 px-3 py-2">
                  {saveError}
                </p>
              )}
            </div>

            {/* Footer */}
            <div className="px-6 pb-6 pt-4 border-t border-border flex justify-end gap-2 sticky bottom-0 bg-card">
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
                onClick={handleSave}
                disabled={saving}
                className="px-4 py-2 rounded-md bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition-colors disabled:opacity-50"
              >
                {saving ? 'Speichern...' : 'Speichern'}
              </button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>

      {/* Unsaved changes confirmation */}
      <AlertDialog.Root open={discardOpen} onOpenChange={setDiscardOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-[60] bg-black/50" />
          <AlertDialog.Content
            {...returnDiscardFocus}
            className="fixed left-1/2 top-1/2 z-[60] -translate-x-1/2 -translate-y-1/2 w-[400px] rounded-lg border border-border bg-card p-6 shadow-xl"
          >
            <AlertDialog.Title className="text-base font-semibold mb-2">
              Änderungen verwerfen?
            </AlertDialog.Title>
            <AlertDialog.Description className="text-sm text-muted-foreground mb-5">
              Es gibt ungespeicherte Änderungen. Wenn du jetzt schließt, gehen sie verloren.
            </AlertDialog.Description>
            <div className="flex justify-end gap-2">
              <AlertDialog.Cancel asChild>
                <button
                  type="button"
                  className="px-4 py-2 rounded-md border border-border text-sm hover:bg-muted transition-colors"
                >
                  Abbrechen
                </button>
              </AlertDialog.Cancel>
              <AlertDialog.Action asChild>
                <button
                  type="button"
                  onClick={handleDiscard}
                  className="px-4 py-2 rounded-md bg-destructive text-destructive-foreground text-sm font-medium hover:bg-destructive/90 transition-colors"
                >
                  Verwerfen
                </button>
              </AlertDialog.Action>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </>
  );
}

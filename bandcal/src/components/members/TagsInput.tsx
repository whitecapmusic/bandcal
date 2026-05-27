import { useId, useState, useRef, useEffect } from 'react';
import { X } from 'lucide-react';
import { cn } from '@/lib/utils';

const PRESET_TAGS = [
  'Gitarre',
  'Bass',
  'Schlagzeug',
  'Keyboards',
  'Gesang',
  'Backing Vocals',
  'Technik',
  'Licht',
  'Sound',
];

interface TagsInputProps {
  value: string[];
  onChange: (tags: string[]) => void;
  ariaLabel?: string;
}

export function TagsInput({ value, onChange, ariaLabel }: TagsInputProps) {
  const [inputVal, setInputVal] = useState('');
  const [open, setOpen] = useState(false);
  const [activeIdx, setActiveIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const listboxId = useId();
  const optionIdPrefix = useId();

  function addTag(tag: string) {
    const trimmed = tag.trim();
    if (!trimmed || value.includes(trimmed)) return;
    onChange([...value, trimmed]);
    setInputVal('');
    setOpen(false);
    setActiveIdx(0);
    inputRef.current?.focus();
  }

  function removeTag(tag: string) {
    onChange(value.filter((t) => t !== tag));
  }

  function handleInputChange(e: React.ChangeEvent<HTMLInputElement>) {
    setInputVal(e.target.value);
    setOpen(true);
    setActiveIdx(0);
  }

  function handleInputFocus() {
    setOpen(true);
  }

  // Close dropdown when clicking outside
  useEffect(() => {
    if (!open) return;
    function handleMouseDown(e: MouseEvent) {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    }
    document.addEventListener('mousedown', handleMouseDown);
    return () => document.removeEventListener('mousedown', handleMouseDown);
  }, [open]);

  const filteredSuggestions = PRESET_TAGS.filter(
    (t) =>
      !value.includes(t) && (inputVal === '' || t.toLowerCase().includes(inputVal.toLowerCase())),
  );

  const showCustomOption =
    inputVal.trim() !== '' &&
    !PRESET_TAGS.includes(inputVal.trim()) &&
    !value.includes(inputVal.trim());

  type Option = { value: string; label: string };
  const options: Option[] = [
    ...filteredSuggestions.map((t) => ({ value: t, label: t })),
    ...(showCustomOption
      ? [{ value: inputVal.trim(), label: `“${inputVal}” hinzufügen` }]
      : []),
  ];
  const hasOptions = options.length > 0;
  const safeActiveIdx = hasOptions ? Math.min(activeIdx, options.length - 1) : 0;

  function handleKeyDown(e: React.KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'Enter') {
      e.preventDefault();
      if (open && hasOptions) {
        addTag(options[safeActiveIdx].value);
      } else if (inputVal.trim()) {
        addTag(inputVal);
      }
    } else if (e.key === ',') {
      e.preventDefault();
      if (inputVal.trim()) addTag(inputVal);
    } else if (e.key === 'ArrowDown') {
      if (!hasOptions) return;
      e.preventDefault();
      setOpen(true);
      setActiveIdx((idx) => (idx + 1) % options.length);
    } else if (e.key === 'ArrowUp') {
      if (!hasOptions) return;
      e.preventDefault();
      setOpen(true);
      setActiveIdx((idx) => (idx - 1 + options.length) % options.length);
    } else if (e.key === 'Backspace' && inputVal === '' && value.length > 0) {
      onChange(value.slice(0, -1));
    } else if (e.key === 'Escape') {
      setOpen(false);
    }
  }

  return (
    <div ref={containerRef} className="relative">
      {/* eslint-disable-next-line jsx-a11y/no-static-element-interactions, jsx-a11y/click-events-have-key-events */}
      <div
        className={cn(
          'flex flex-wrap gap-1.5 min-h-9 w-full rounded-md border border-input bg-transparent px-3 py-1.5',
          'focus-within:border-ring focus-within:ring-ring/50 focus-within:ring-[3px]',
        )}
        onClick={() => inputRef.current?.focus()}
      >
        {value.map((tag) => (
          <span
            key={tag}
            className="inline-flex items-center gap-1 bg-secondary text-secondary-foreground text-xs px-2 py-0.5 rounded-full"
          >
            {tag}
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                removeTag(tag);
              }}
              className="hover:opacity-70 transition-opacity"
              aria-label={`${tag} entfernen`}
            >
              <X size={12} />
            </button>
          </span>
        ))}
        <input
          ref={inputRef}
          value={inputVal}
          onChange={handleInputChange}
          onFocus={handleInputFocus}
          onKeyDown={handleKeyDown}
          aria-label={ariaLabel}
          role="combobox"
          aria-expanded={open && hasOptions}
          aria-haspopup="listbox"
          aria-controls={listboxId}
          aria-autocomplete="list"
          aria-activedescendant={
            open && hasOptions ? `${optionIdPrefix}-${safeActiveIdx}` : undefined
          }
          className="flex-1 min-w-24 bg-transparent text-sm outline-none placeholder:text-muted-foreground"
          placeholder={value.length === 0 ? 'Tags hinzufügen...' : ''}
        />
      </div>

      {open && hasOptions && (
        <div
          className={cn(
            'absolute top-full left-0 right-0 z-[100] mt-1',
            'rounded-md border border-border bg-popover text-popover-foreground shadow-md',
          )}
        >
          <ul
            id={listboxId}
            role="listbox"
            aria-label={ariaLabel ?? 'Tags'}
            className="max-h-48 overflow-y-auto p-1"
          >
            {options.map((opt, idx) => {
              const isActive = idx === safeActiveIdx;
              const isCustom = idx >= filteredSuggestions.length;
              return (
                <li
                  key={`${isCustom ? 'custom' : 'preset'}-${opt.value}`}
                  id={`${optionIdPrefix}-${idx}`}
                  role="option"
                  aria-selected={isActive}
                >
                  <button
                    type="button"
                    onMouseDown={(e) => {
                      e.preventDefault();
                      addTag(opt.value);
                    }}
                    onMouseEnter={() => setActiveIdx(idx)}
                    className={cn(
                      'w-full text-left text-sm px-2 py-1.5 rounded-sm cursor-pointer',
                      isActive
                        ? 'bg-accent text-accent-foreground'
                        : 'hover:bg-accent hover:text-accent-foreground',
                      isCustom && !isActive && 'text-muted-foreground',
                    )}
                  >
                    {opt.label}
                  </button>
                </li>
              );
            })}
          </ul>
        </div>
      )}
    </div>
  );
}

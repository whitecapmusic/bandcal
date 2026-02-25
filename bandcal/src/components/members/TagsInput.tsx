import { useState, useRef, useEffect } from 'react';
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
  const inputRef = useRef<HTMLInputElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);

  function addTag(tag: string) {
    const trimmed = tag.trim();
    if (!trimmed || value.includes(trimmed)) return;
    onChange([...value, trimmed]);
    setInputVal('');
    inputRef.current?.focus();
  }

  function removeTag(tag: string) {
    onChange(value.filter((t) => t !== tag));
  }

  function handleKeyDown(e: React.KeyboardEvent<HTMLInputElement>) {
    if (e.key === 'Enter' || e.key === ',') {
      e.preventDefault();
      if (inputVal.trim()) addTag(inputVal);
    } else if (e.key === 'Backspace' && inputVal === '' && value.length > 0) {
      onChange(value.slice(0, -1));
    } else if (e.key === 'Escape') {
      setOpen(false);
    }
  }

  function handleInputChange(e: React.ChangeEvent<HTMLInputElement>) {
    setInputVal(e.target.value);
    setOpen(true);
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

  const hasOptions = filteredSuggestions.length > 0 || showCustomOption;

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
          <div className="max-h-48 overflow-y-auto p-1">
            {filteredSuggestions.map((tag) => (
              <button
                key={tag}
                type="button"
                onMouseDown={(e) => {
                  e.preventDefault();
                  addTag(tag);
                }}
                className="w-full text-left text-sm px-2 py-1.5 rounded-sm hover:bg-accent hover:text-accent-foreground cursor-pointer"
              >
                {tag}
              </button>
            ))}
            {showCustomOption && (
              <button
                type="button"
                onMouseDown={(e) => {
                  e.preventDefault();
                  addTag(inputVal);
                }}
                className="w-full text-left text-sm px-2 py-1.5 rounded-sm hover:bg-accent hover:text-accent-foreground cursor-pointer text-muted-foreground"
              >
                &ldquo;{inputVal}&rdquo; hinzufügen
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

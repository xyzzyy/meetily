"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { LANGUAGE_OPTIONS } from "@/lib/summary-languages";
import { useRecentLanguages } from "@/hooks/useRecentLanguages";

interface LanguagePickerPopoverProps {
  value: string | null;
  onChange: (code: string | null) => void;
  onClose?: () => void;
  mode?: "meeting" | "settings";
  autoSubtitle?: string;
}

function matchesQuery(option: { code: string; label: string }, filter: string): boolean {
  return (
    !filter ||
    option.code.toLowerCase().includes(filter) ||
    option.label.toLowerCase().includes(filter)
  );
}

interface OptionRowProps {
  selected: boolean;
  onSelect: () => void;
  children: React.ReactNode;
}

function OptionRow({ selected, onSelect, children }: OptionRowProps) {
  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={onSelect}
      className={`flex w-full items-center justify-between px-3 py-1.5 text-sm hover:bg-gray-50 dark:hover:bg-ink-800/50 text-left ${
        selected ? "text-blue-600 dark:text-blue-400 font-medium" : "text-gray-800 dark:text-ink-100"
      }`}
    >
      {children}
      {selected && <span className="text-blue-600 dark:text-blue-400" aria-hidden="true">✓</span>}
    </button>
  );
}

export function LanguagePickerPopover({
  value,
  onChange,
  mode = "meeting",
  autoSubtitle,
}: LanguagePickerPopoverProps) {
  const { recents } = useRecentLanguages();
  const [query, setQuery] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const filter = query.trim().toLowerCase();
  const recentCodes = useMemo(() => new Set(recents), [recents]);

  const filteredAll = useMemo(() => {
    const options = mode === "meeting"
      ? LANGUAGE_OPTIONS.filter((l) => !recentCodes.has(l.code))
      : LANGUAGE_OPTIONS;
    return filter ? options.filter((l) => matchesQuery(l, filter)) : options;
  }, [filter, mode, recentCodes]);

  const recentsResolved = useMemo(
    () =>
      recents
        .map((code) => LANGUAGE_OPTIONS.find((l) => l.code === code))
        .filter((l): l is (typeof LANGUAGE_OPTIONS)[number] => Boolean(l))
        .filter((l) => matchesQuery(l, filter)),
    [recents, filter],
  );

  const showAuto = mode === "meeting" && (!filter || "auto".includes(filter));
  const showRecents = mode === "meeting" && recentsResolved.length > 0;
  const hasNoResults =
    filteredAll.length === 0 && recentsResolved.length === 0 && !showAuto;

  return (
    <div
      className="w-72 rounded-lg bg-white dark:bg-ink-900 border border-gray-200 dark:border-ink-800 shadow-lg overflow-hidden"
      role="dialog"
      aria-label="Pick summary language"
    >
      <div className="flex items-center gap-2 px-3 py-2.5 border-b border-gray-100 dark:border-ink-800">
        <span className="text-gray-400 text-sm">🔍</span>
        <input
          ref={inputRef}
          type="text"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          placeholder="Search language..."
          className="flex-1 text-sm text-gray-900 dark:text-ink-100 bg-transparent border-none outline-none placeholder-gray-400"
        />
      </div>

      <div className="max-h-80 overflow-y-auto py-1">
        {showRecents && (
          <>
            <div className="px-3 pt-1 pb-1 text-[10px] font-semibold uppercase tracking-wider text-gray-400">
              Recently Used
            </div>
            {recentsResolved.map((opt) => (
              <OptionRow
                key={`recent-${opt.code}`}
                selected={value === opt.code}
                onSelect={() => onChange(opt.code)}
              >
                <span>
                  {opt.label}{" "}
                  <span className="text-xs text-gray-400">({opt.code})</span>
                </span>
              </OptionRow>
            ))}
            <div className="my-1 h-px bg-gray-100 dark:bg-ink-800" />
          </>
        )}

        {showAuto && (
          <OptionRow selected={value === null} onSelect={() => onChange(null)}>
            <span className="flex flex-col">
              <span>Auto</span>
              {autoSubtitle && (
                <span className="text-xs font-normal text-gray-400">{autoSubtitle}</span>
              )}
            </span>
          </OptionRow>
        )}

        {filteredAll.length > 0 && (
          <div className="px-3 pt-1 pb-1 text-[10px] font-semibold uppercase tracking-wider text-gray-400">
            {mode === "meeting" ? "Other Languages" : "All Languages"}
          </div>
        )}

        {filteredAll.map((opt) => (
          <OptionRow
            key={`all-${opt.code}`}
            selected={value === opt.code}
            onSelect={() => onChange(opt.code)}
          >
            <span>
              {opt.label}{" "}
              <span className="text-xs text-gray-400">({opt.code})</span>
            </span>
          </OptionRow>
        ))}

        {hasNoResults && (
          <div className="px-3 py-2 text-sm text-gray-400">No matches</div>
        )}
      </div>
    </div>
  );
}

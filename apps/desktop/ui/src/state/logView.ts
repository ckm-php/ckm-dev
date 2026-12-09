import type { LogChunk, LogLevel, LogLine, LogSource } from '../bridge';

/** The most lines the page keeps; older ones drop off the top. */
export const MAX_LINES = 2000;
/** How often Follow asks for new lines while the page is visible. */
export const FOLLOW_MS = 2000;

/** The level filter: every line, warnings and errors, or errors only. */
export type LevelFilter = 'all' | 'warning' | 'error';

/** A line with a key that stays the same while it is shown. */
export interface ShownLine extends LogLine {
  key: number;
}

export interface LogView {
  lines: ShownLine[];
  /** Where the next `logRead` starts. */
  offset: number;
  /** Older lines were left out, by the reader's cap or by `MAX_LINES`. */
  truncated: boolean;
  /** The key the next line gets. */
  next: number;
}

function keyed(lines: LogLine[], next: number): ShownLine[] {
  return lines.map((line, i) => ({ ...line, key: next + i }));
}

function capped(view: LogView): LogView {
  if (view.lines.length <= MAX_LINES) return view;
  return { ...view, lines: view.lines.slice(-MAX_LINES), truncated: true };
}

/** The view a log opens with: the end of the file. */
export function viewFromTail(chunk: LogChunk): LogView {
  return capped({
    lines: keyed(chunk.lines, 0),
    offset: chunk.offset,
    truncated: chunk.truncated,
    next: chunk.lines.length,
  });
}

/**
 * Adds what Follow read. A reset (the log was rotated) starts the view over with the new file;
 * a read with nothing new returns the same view, so nothing re-renders.
 */
export function appendChunk(view: LogView, chunk: LogChunk): LogView {
  if (chunk.reset) {
    return capped({
      lines: keyed(chunk.lines, view.next),
      offset: chunk.offset,
      truncated: chunk.truncated,
      next: view.next + chunk.lines.length,
    });
  }
  if (chunk.lines.length === 0 && chunk.offset === view.offset) return view;
  return capped({
    lines: [...view.lines, ...keyed(chunk.lines, view.next)],
    offset: chunk.offset,
    truncated: view.truncated || chunk.truncated,
    next: view.next + chunk.lines.length,
  });
}

function matchesLevel(level: LogLevel | null, filter: LevelFilter): boolean {
  switch (filter) {
    case 'all':
      return true;
    case 'warning':
      return level === 'error' || level === 'warning';
    case 'error':
      return level === 'error';
  }
}

/** The lines the filter and the search (any case) let through. */
export function filterLines(lines: ShownLine[], level: LevelFilter, search: string): ShownLine[] {
  const needle = search.trim().toLowerCase();
  if (level === 'all' && needle === '') return lines;
  return lines.filter(
    (line) =>
      matchesLevel(line.level, level) &&
      (needle === '' || line.text.toLowerCase().includes(needle)),
  );
}

export interface SourceGroup {
  label: string;
  sources: LogSource[];
}

/** The list's groups in the reader's order: the engine and services, then the sites. */
export function groupSources(sources: LogSource[]): SourceGroup[] {
  const groups: SourceGroup[] = [
    {
      label: 'Engine and services',
      sources: sources.filter((s) => s.kind === 'engine' || s.kind === 'service'),
    },
    {
      label: 'Sites',
      sources: sources.filter((s) => s.kind === 'site_access' || s.kind === 'site_error'),
    },
  ];
  return groups.filter((group) => group.sources.length > 0);
}

/** A site's access or error log id. */
export function siteLogId(slug: string, which: 'access' | 'error'): string {
  return `site:${slug}:${which}`;
}

/** The log of a PHP line's FPM service (`8.5` → `service:php-8-5`), where PHP's own errors go. */
export function phpLogId(line: string): string {
  return `service:php-${line.split('.').join('-')}`;
}

/** A file size for the list: `512 B`, `1.5 KB`, `2.3 MB`. */
export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

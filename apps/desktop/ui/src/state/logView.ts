import type { LogChunk, LogLine } from '../bridge';

/** Older lines drop off. */
export const MAX_LINES = 2000;
/** How often Follow asks for new lines while the view is visible. */
export const FOLLOW_MS = 2000;

/** A line with a key that stays the same while it is shown. */
export interface ShownLine extends LogLine {
  key: number;
}

export interface LogView {
  lines: ShownLine[];
  offset: number;
  truncated: boolean;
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

/** A rotated log starts over; nothing new returns the same view. */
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

/** A site's access or error log id. */
export function siteLogId(slug: string, which: 'access' | 'error'): string {
  return `site:${slug}:${which}`;
}

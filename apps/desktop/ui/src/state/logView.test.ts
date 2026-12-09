import { describe, expect, it } from 'vitest';
import type { LogChunk, LogLine } from '../bridge';
import { MAX_LINES, appendChunk, viewFromTail } from './logView';

const line = (text: string, level: LogLine['level'] = null): LogLine => ({ text, level });

const chunk = (lines: LogLine[], offset: number, extra: Partial<LogChunk> = {}): LogChunk => ({
  id: 'site:myapp:access',
  lines,
  offset,
  reset: false,
  truncated: false,
  ...extra,
});

describe('appendChunk', () => {
  it('keeps the newest MAX_LINES lines with unique keys and marks the view truncated', () => {
    const start = viewFromTail(chunk([line('first')], 6));
    const many = Array.from({ length: MAX_LINES + 5 }, (_, n) => line(`line ${n}`));
    const view = appendChunk(start, chunk(many, 9000));

    expect(view.lines).toHaveLength(MAX_LINES);
    expect(view.lines[0]?.text).toBe('line 5');
    expect(view.lines.at(-1)?.text).toBe(`line ${MAX_LINES + 4}`);
    expect(new Set(view.lines.map((l) => l.key)).size).toBe(MAX_LINES);
    expect(view.truncated).toBe(true);
    expect(view.offset).toBe(9000);
  });

  it('starts over after a rotation and keeps the same view when nothing is new', () => {
    const start = viewFromTail(chunk([line('old a'), line('old b')], 12));
    expect(appendChunk(start, chunk([], 12))).toBe(start);

    const rotated = appendChunk(start, chunk([line('new')], 4, { reset: true }));
    expect(rotated.lines.map((l) => l.text)).toEqual(['new']);
    expect(rotated.offset).toBe(4);
    // New keys, so React never reuses an old row for a new line.
    expect(rotated.lines[0]?.key).toBe(2);
  });
});

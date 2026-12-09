import { useEffect, useRef } from 'react';
import type { LogLevel } from '../bridge';
import type { ShownLine } from '../state/logView';
import { cx } from './cx';

export interface LogViewerProps {
  /** The lines to show, oldest first (a `LogView`'s lines, filtered or not). */
  lines: readonly ShownLine[];
  /** The log's end is still loading. */
  loading: boolean;
  /** Keep the newest line in sight while the reader is at the bottom. */
  follow: boolean;
  /** Accessible name, for example "nginx log lines". */
  label: string;
  /** Shown when there are no lines; defaults to "This log is empty." */
  emptyText?: string;
}

const LEVEL_LABELS: Record<LogLevel, string> = {
  error: 'Error',
  warning: 'Warn',
  info: 'Info',
  debug: 'Debug',
};

/** How close to the bottom, in pixels, still counts as reading the newest lines. */
const BOTTOM_SLACK = 24;

/**
 * The lines of one log, with their levels. Reading (the end, then Follow) is `useLogFollow`'s;
 * the toolbar (Follow, search, level) belongs to the page that shows the viewer.
 */
export function LogViewer({
  lines,
  loading,
  follow,
  label,
  emptyText = 'This log is empty.',
}: LogViewerProps) {
  const bodyRef = useRef<HTMLDivElement>(null);
  const atBottomRef = useRef(true);

  useEffect(() => {
    const body = bodyRef.current;
    if (body && follow && atBottomRef.current) body.scrollTop = body.scrollHeight;
  }, [lines, follow]);

  const onScroll = () => {
    const body = bodyRef.current;
    if (!body) return;
    atBottomRef.current = body.scrollHeight - body.scrollTop - body.clientHeight < BOTTOM_SLACK;
  };

  return (
    <div
      ref={bodyRef}
      className="log-body"
      role="log"
      aria-live="off"
      aria-label={label}
      aria-busy={loading || undefined}
      tabIndex={0}
      onScroll={onScroll}
    >
      {loading ? (
        <p className="log-empty">Loading…</p>
      ) : (
        lines.length === 0 && <p className="log-empty">{emptyText}</p>
      )}
      {lines.map((line) => (
        <div key={line.key} className={cx('log-line', line.level && `log-line-${line.level}`)}>
          <span className={cx('log-level', line.level && `log-level-${line.level}`)}>
            {line.level ? LEVEL_LABELS[line.level] : ''}
          </span>
          <span className="log-text">{line.text}</span>
        </div>
      ))}
    </div>
  );
}

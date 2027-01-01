import { useEffect, useRef } from 'react';
import type { LogLevel } from '../bridge';
import type { ShownLine } from '../state/logView';
import { cx } from './cx';

export interface LogViewerProps {
  /** Oldest first. */
  lines: readonly ShownLine[];
  loading: boolean;
  /** Only while the reader is at the bottom. */
  follow: boolean;
  label: string;
  emptyText?: string;
}

const LEVEL_LABELS: Record<LogLevel, string> = {
  error: 'Error',
  warning: 'Warn',
  info: 'Info',
  debug: 'Debug',
};

/** Pixels that still count as the bottom. */
const BOTTOM_SLACK = 24;

/** Reading is `useLogFollow`'s; the toolbar is the page's. */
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

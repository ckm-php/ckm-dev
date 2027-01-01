import { cx } from './cx';

export type Status = 'running' | 'stopped' | 'starting' | 'failed' | 'unknown';

const LABELS: Record<Status, string> = {
  running: 'Running',
  stopped: 'Stopped',
  starting: 'Starting',
  failed: 'Failed',
  unknown: 'Unknown',
};

/** The word carries the meaning, not only colour. */
export function StatusPill({ status, label }: { status: Status; label?: string }) {
  return (
    <span className={cx('status-pill', `status-${status}`)}>
      <span className="status-dot" aria-hidden="true" />
      {label ?? LABELS[status]}
    </span>
  );
}

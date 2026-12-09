import { cx } from './cx';

export interface ProgressProps {
  /** Omit for an indeterminate bar. */
  value?: number;
  max?: number;
  label: string;
  className?: string;
}

/** Native `<progress>`; its width is set in CSS, never inline. */
export function Progress({ value, max = 100, label, className }: ProgressProps) {
  return (
    <progress className={cx('progress', className)} value={value} max={max} aria-label={label} />
  );
}

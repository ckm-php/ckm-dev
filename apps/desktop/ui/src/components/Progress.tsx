import { cx } from './cx';

export interface ProgressProps {
  /** Omit for indeterminate. */
  value?: number;
  max?: number;
  label: string;
  className?: string;
}

/** Width set in CSS, never inline (CSP). */
export function Progress({ value, max = 100, label, className }: ProgressProps) {
  return (
    <progress className={cx('progress', className)} value={value} max={max} aria-label={label} />
  );
}

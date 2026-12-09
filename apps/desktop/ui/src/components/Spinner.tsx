import { cx } from './cx';
import { LoaderCircle } from './icons';

export function Spinner({
  size = 16,
  label,
  className,
}: {
  size?: number;
  label?: string;
  className?: string;
}) {
  return (
    <span className={cx('spinner', className)} role={label ? 'status' : undefined}>
      <LoaderCircle size={size} aria-hidden="true" />
      {label && <span className="visually-hidden">{label}</span>}
    </span>
  );
}

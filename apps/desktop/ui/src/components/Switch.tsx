import { useId } from 'react';
import { cx } from './cx';

export interface SwitchProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label: string;
  description?: string;
  disabled?: boolean;
  /** Keeps the label as the accessible name only. */
  hideLabel?: boolean;
}

export function Switch({
  checked,
  onChange,
  label,
  description,
  disabled,
  hideLabel,
}: SwitchProps) {
  const id = useId();
  return (
    <div className={cx('switch-field', disabled && 'is-disabled')}>
      <div className="switch-text">
        <label htmlFor={id} className={cx('switch-label', hideLabel && 'visually-hidden')}>
          {label}
        </label>
        {description && (
          <p id={`${id}-desc`} className="switch-description">
            {description}
          </p>
        )}
      </div>
      <button
        id={id}
        type="button"
        role="switch"
        aria-checked={checked}
        aria-describedby={description ? `${id}-desc` : undefined}
        disabled={disabled}
        className="switch"
        onClick={() => onChange(!checked)}
      >
        <span className="switch-thumb" aria-hidden="true" />
      </button>
    </div>
  );
}

import { cx } from './cx';

export interface TabOption<T extends string> {
  value: T;
  label: string;
  count?: number;
}

export interface TabsProps<T extends string> {
  options: TabOption<T>[];
  value: T;
  onChange: (value: T) => void;
  /** Accessible name for the group, for example "Show runtimes". */
  label: string;
}

/** A segmented filter: a radio group drawn as joined buttons. Arrow keys move the choice. */
export function Tabs<T extends string>({ options, value, onChange, label }: TabsProps<T>) {
  const move = (delta: number) => {
    const i = options.findIndex((o) => o.value === value);
    const next = options[(i + delta + options.length) % options.length];
    if (next) onChange(next.value);
  };
  return (
    <div
      className="segmented"
      role="radiogroup"
      aria-label={label}
      onKeyDown={(e) => {
        if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
          e.preventDefault();
          move(1);
        } else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
          e.preventDefault();
          move(-1);
        }
      }}
    >
      {options.map((o) => {
        const selected = o.value === value;
        return (
          <button
            key={o.value}
            type="button"
            role="radio"
            aria-checked={selected}
            tabIndex={selected ? 0 : -1}
            className={cx('segmented-item', selected && 'is-selected')}
            onClick={() => onChange(o.value)}
          >
            {o.label}
            {o.count !== undefined && <span className="segmented-count">{o.count}</span>}
          </button>
        );
      })}
    </div>
  );
}

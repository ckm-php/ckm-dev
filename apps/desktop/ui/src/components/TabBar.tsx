import type { KeyboardEvent, ReactNode } from 'react';
import { cx } from './cx';

export interface TabBarTab<T extends string> {
  value: T;
  label: string;
}

export interface TabBarProps<T extends string> {
  tabs: readonly TabBarTab<T>[];
  value: T;
  /** Also on arrow keys, Home and End. */
  onChange: (value: T) => void;
  label: string;
  /** `<idPrefix>-tab-<value>` and `-panel-<value>`. */
  idPrefix: string;
}

/** A real tablist: only the selected tab is in Tab order. */
export function TabBar<T extends string>({
  tabs,
  value,
  onChange,
  label,
  idPrefix,
}: TabBarProps<T>) {
  const select = (index: number) => {
    const next = tabs[(index + tabs.length) % tabs.length];
    if (!next) return;
    onChange(next.value);
    document.getElementById(tabId(idPrefix, next.value))?.focus();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const current = tabs.findIndex((tab) => tab.value === value);
    const moves: Record<string, number> = {
      ArrowRight: current + 1,
      ArrowLeft: current - 1,
      Home: 0,
      End: tabs.length - 1,
    };
    const target = moves[event.key];
    if (target === undefined) return;
    event.preventDefault();
    select(target);
  };

  return (
    <div className="tabbar" role="tablist" aria-label={label} onKeyDown={onKeyDown}>
      {tabs.map((tab) => {
        const selected = tab.value === value;
        return (
          <button
            key={tab.value}
            id={tabId(idPrefix, tab.value)}
            type="button"
            role="tab"
            aria-selected={selected}
            aria-controls={panelId(idPrefix, tab.value)}
            tabIndex={selected ? 0 : -1}
            className={cx('tabbar-tab', selected && 'is-selected')}
            onClick={() => onChange(tab.value)}
          >
            {tab.label}
          </button>
        );
      })}
    </div>
  );
}

export interface TabPanelProps {
  idPrefix: string;
  value: string;
  children: ReactNode;
}

/** The selected tab's content, labelled by its tab. */
export function TabPanel({ idPrefix, value, children }: TabPanelProps) {
  return (
    <div
      id={panelId(idPrefix, value)}
      className="tabbar-panel"
      role="tabpanel"
      aria-labelledby={tabId(idPrefix, value)}
      tabIndex={0}
    >
      {children}
    </div>
  );
}

function tabId(prefix: string, value: string): string {
  return `${prefix}-tab-${value}`;
}

function panelId(prefix: string, value: string): string {
  return `${prefix}-panel-${value}`;
}

import type { ReactNode } from 'react';
import { cx } from './cx';
import { ChevronRight, type IconType } from './icons';

export interface ListRowProps {
  icon?: IconType;
  title: ReactNode;
  subtitle?: ReactNode;
  trailing?: ReactNode;
  /** The whole row becomes the link; trailing buttons keep their clicks. */
  href?: string;
  linkLabel?: string;
  current?: boolean;
}

/** Wrap rows in `<ul className="list">`. */
export function ListRow({
  icon: Icon,
  title,
  subtitle,
  trailing,
  href,
  linkLabel,
  current = false,
}: ListRowProps) {
  // On the link, where focus lands.
  const currentAttr = current ? ('true' as const) : undefined;
  return (
    <li
      className={cx('list-row', current && 'is-current')}
      aria-current={href ? undefined : currentAttr}
    >
      {Icon && (
        <span className="list-row-icon">
          <Icon size={18} aria-hidden="true" />
        </span>
      )}
      <div className="list-row-text">
        <div className="list-row-title">
          {href ? (
            <a className="row-link" href={href} aria-label={linkLabel} aria-current={currentAttr}>
              {title}
            </a>
          ) : (
            title
          )}
        </div>
        {subtitle && <div className="list-row-subtitle">{subtitle}</div>}
      </div>
      {(trailing || href) && (
        <div className="list-row-trailing">
          {trailing}
          {href && <ChevronRight size={16} className="list-row-chevron" aria-hidden="true" />}
        </div>
      )}
    </li>
  );
}

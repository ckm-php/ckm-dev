import type { ReactNode } from 'react';
import { cx } from './cx';
import { ChevronRight, type IconType } from './icons';

export interface ListRowProps {
  icon?: IconType;
  title: ReactNode;
  subtitle?: ReactNode;
  /** Status pills, buttons and other trailing content. */
  trailing?: ReactNode;
  /**
   * Where the row goes: the whole row becomes the link (with a hover and a chevron), while the
   * trailing buttons stay above it and keep their own clicks. A chevron means "go to", a button
   * means "do".
   */
  href?: string;
  /** The link's accessible name when the title alone does not say where it goes. */
  linkLabel?: string;
  /** The row whose details show below it: tinted, and read out as the current one. */
  current?: boolean;
}

/** One row in a `Card flush` list. Rendered as an `<li>`, so wrap rows in `<ul className="list">`. */
export function ListRow({
  icon: Icon,
  title,
  subtitle,
  trailing,
  href,
  linkLabel,
  current = false,
}: ListRowProps) {
  // On the link when there is one, so it is read out where the focus lands.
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

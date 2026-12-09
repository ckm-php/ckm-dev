import type { ReactNode } from 'react';
import type { IconType } from './icons';

export interface ListRowProps {
  icon?: IconType;
  title: ReactNode;
  subtitle?: ReactNode;
  /** Status pills, buttons and other trailing content. */
  trailing?: ReactNode;
}

/** One row in a `Card flush` list. Rendered as an `<li>`, so wrap rows in `<ul className="list">`. */
export function ListRow({ icon: Icon, title, subtitle, trailing }: ListRowProps) {
  return (
    <li className="list-row">
      {Icon && (
        <span className="list-row-icon">
          <Icon size={18} aria-hidden="true" />
        </span>
      )}
      <div className="list-row-text">
        <div className="list-row-title">{title}</div>
        {subtitle && <div className="list-row-subtitle">{subtitle}</div>}
      </div>
      {trailing && <div className="list-row-trailing">{trailing}</div>}
    </li>
  );
}

import type { ReactNode } from 'react';
import { cx } from './cx';
import type { IconType } from './icons';

export interface NavItem {
  id: string;
  label: string;
  icon: IconType;
  /** Link target, for example `#/sites`. */
  href: string;
  /** Small trailing text such as a count. */
  badge?: ReactNode;
}

export interface SidebarProps {
  items: NavItem[];
  activeId: string;
  /** Rendered above the nav, for the engine switch. */
  top?: ReactNode;
  /** Rendered at the bottom, for the "Mock data" label or a version. */
  footer?: ReactNode;
  /** Product name at the very top. */
  brand?: ReactNode;
}

export function Sidebar({ items, activeId, top, footer, brand }: SidebarProps) {
  return (
    <aside className="sidebar">
      {brand && <div className="sidebar-brand">{brand}</div>}
      {top && <div className="sidebar-top">{top}</div>}
      <nav className="sidebar-nav" aria-label="Main">
        <ul>
          {items.map(({ id, label, icon: Icon, href, badge }) => {
            const active = id === activeId;
            return (
              <li key={id}>
                <a
                  href={href}
                  className={cx('sidebar-link', active && 'is-active')}
                  aria-current={active ? 'page' : undefined}
                >
                  <Icon size={16} aria-hidden="true" />
                  <span className="sidebar-link-label">{label}</span>
                  {badge !== undefined && <span className="sidebar-badge">{badge}</span>}
                </a>
              </li>
            );
          })}
        </ul>
      </nav>
      {footer && <div className="sidebar-footer">{footer}</div>}
    </aside>
  );
}

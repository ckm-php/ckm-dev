import type { ReactNode } from 'react';
import { cx } from './cx';
import type { IconType } from './icons';

export interface NavItem {
  id: string;
  label: string;
  icon: IconType;
  /** Link target, for example `#/sites`. */
  href: string;
  /** Small trailing content such as an update count or dot. */
  badge?: ReactNode;
  /** Items with the same section sit together; a divider separates one section from the next. */
  section?: string;
}

export interface SidebarProps {
  items: NavItem[];
  activeId: string;
  /** Rendered beside the brand, for the engine switch. */
  top?: ReactNode;
  /** Rendered at the bottom, for the "Mock data" label. */
  footer?: ReactNode;
  /** Product name at the very top. */
  brand?: ReactNode;
}

/** Consecutive items of one section, in order. */
function sections(items: NavItem[]): NavItem[][] {
  const groups: NavItem[][] = [];
  for (const item of items) {
    const last = groups[groups.length - 1];
    if (last && last[0].section === item.section) last.push(item);
    else groups.push([item]);
  }
  return groups;
}

export function Sidebar({ items, activeId, top, footer, brand }: SidebarProps) {
  return (
    <aside className="sidebar">
      {(brand || top) && (
        <div className="sidebar-header">
          {brand && <div className="sidebar-brand">{brand}</div>}
          {top && <div className="sidebar-top">{top}</div>}
        </div>
      )}
      <nav className="sidebar-nav" aria-label="Main">
        {sections(items).map((group) => (
          <ul key={group[0].id} className="sidebar-section">
            {group.map(({ id, label, icon: Icon, href, badge }) => {
              const active = id === activeId;
              return (
                <li key={id}>
                  <a
                    href={href}
                    className={cx('sidebar-link', active && 'is-active')}
                    aria-current={active ? 'page' : undefined}
                  >
                    <Icon size={18} aria-hidden="true" />
                    <span className="sidebar-link-label">{label}</span>
                    {badge !== undefined && <span className="sidebar-badge">{badge}</span>}
                  </a>
                </li>
              );
            })}
          </ul>
        ))}
      </nav>
      {footer && <div className="sidebar-footer">{footer}</div>}
    </aside>
  );
}

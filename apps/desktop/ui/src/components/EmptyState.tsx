import type { ReactNode } from 'react';
import type { IconType } from './icons';

export interface EmptyStateProps {
  icon?: IconType;
  title: ReactNode;
  hint?: ReactNode;
  action?: ReactNode;
}

/** A tinted icon, a title, one line and at most one main action. */
export function EmptyState({ icon: Icon, title, hint, action }: EmptyStateProps) {
  return (
    <div className="empty-state">
      {Icon && (
        <span className="empty-state-icon">
          <Icon size={26} aria-hidden="true" />
        </span>
      )}
      <p className="empty-state-title">{title}</p>
      {hint && <p className="empty-state-hint">{hint}</p>}
      {action && <div className="empty-state-action">{action}</div>}
    </div>
  );
}

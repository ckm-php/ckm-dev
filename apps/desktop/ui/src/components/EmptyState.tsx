import type { ReactNode } from 'react';
import type { IconType } from './icons';

export interface EmptyStateProps {
  icon?: IconType;
  title: ReactNode;
  hint?: ReactNode;
  action?: ReactNode;
}

export function EmptyState({ icon: Icon, title, hint, action }: EmptyStateProps) {
  return (
    <div className="empty-state">
      {Icon && <Icon size={32} className="empty-state-icon" aria-hidden="true" />}
      <p className="empty-state-title">{title}</p>
      {hint && <p className="empty-state-hint">{hint}</p>}
      {action && <div className="empty-state-action">{action}</div>}
    </div>
  );
}

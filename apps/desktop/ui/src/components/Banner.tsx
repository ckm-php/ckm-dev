import type { ReactNode } from 'react';
import { cx } from './cx';
import { CircleExclamationPoint, Info, TriangleExclamationPoint, X, type IconType } from './icons';

export type BannerKind = 'info' | 'warning' | 'danger';

const ICONS: Record<BannerKind, IconType> = {
  info: Info,
  warning: TriangleExclamationPoint,
  danger: CircleExclamationPoint,
};

export interface BannerProps {
  kind?: BannerKind;
  title?: ReactNode;
  children?: ReactNode;
  /** Buttons shown at the end of the banner. */
  actions?: ReactNode;
  /** When given, a close button calls it. */
  onDismiss?: () => void;
}

/** An inline message. Danger banners use `role="alert"`, the others `role="status"`. */
export function Banner({ kind = 'info', title, children, actions, onDismiss }: BannerProps) {
  const Icon = ICONS[kind];
  return (
    <div className={cx('banner', `banner-${kind}`)} role={kind === 'danger' ? 'alert' : 'status'}>
      <Icon size={18} className="banner-icon" aria-hidden="true" />
      <div className="banner-body">
        {title && <p className="banner-title">{title}</p>}
        {children && <div className="banner-text">{children}</div>}
      </div>
      {actions && <div className="banner-actions">{actions}</div>}
      {onDismiss && (
        <button type="button" className="banner-close" aria-label="Dismiss" onClick={onDismiss}>
          <X size={16} aria-hidden="true" />
        </button>
      )}
    </div>
  );
}

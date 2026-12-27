import type { HTMLAttributes, ReactNode } from 'react';
import { cx } from './cx';

export interface CardProps extends Omit<HTMLAttributes<HTMLElement>, 'title'> {
  title?: ReactNode;
  /** One muted line under the title: what the card is for. */
  description?: ReactNode;
  actions?: ReactNode;
  /** Drops the body padding, for lists of `ListRow`s. */
  flush?: boolean;
}

export function Card({
  title,
  description,
  actions,
  flush,
  className,
  children,
  ...rest
}: CardProps) {
  return (
    <section {...rest} className={cx('card', className)}>
      {(title || actions) && (
        <header className="card-header">
          <div className="card-heading">
            {title && <h2 className="card-title">{title}</h2>}
            {description && <p className="card-description">{description}</p>}
          </div>
          {actions && <div className="card-actions">{actions}</div>}
        </header>
      )}
      <div className={cx('card-body', flush && 'card-body-flush')}>{children}</div>
    </section>
  );
}

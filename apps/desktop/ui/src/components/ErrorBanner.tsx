import type { ReactNode } from 'react';
import type { MappedError } from '../state/errorMap';
import { Banner } from './Banner';

interface ErrorBannerProps {
  error: MappedError;
  /** A heading above the short text; without it the short text is the heading. */
  title?: ReactNode;
  /** Buttons such as Retry. */
  actions?: ReactNode;
  onDismiss?: () => void;
}

/** A failed action: the short text, with the full message behind "Details". */
export function ErrorBanner({ error, title, actions, onDismiss }: ErrorBannerProps) {
  const hasDetails = error.details !== error.text;
  return (
    <Banner kind="danger" title={title ?? error.text} actions={actions} onDismiss={onDismiss}>
      {title && <p>{error.text}</p>}
      {hasDetails && (
        <details className="error-details">
          <summary>Details</summary>
          <p className="mono">{error.details}</p>
        </details>
      )}
    </Banner>
  );
}

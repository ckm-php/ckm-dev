import { useEffect, useId, useRef, type ReactNode } from 'react';
import { Button } from './Button';
import { cx } from './cx';
import { X } from './icons';

export interface ModalProps {
  open: boolean;
  title: ReactNode;
  /** A line under the title, for example the runtime's description. */
  subtitle?: ReactNode;
  /** Escape, the close button, and the caller's own Cancel all end here. */
  onClose: () => void;
  children: ReactNode;
  /** Buttons along the bottom, right-aligned. */
  footer?: ReactNode;
  /** `md` fits a short form or the update notes; `lg` fits tabs and a log. */
  size?: 'md' | 'lg';
}

/**
 * A modal built on native `<dialog>.showModal()`, like ConfirmDialog: focus trapping, Escape and
 * the backdrop come from the platform. The caller owns `open` (a route or state), so Escape only
 * asks `onClose` and never closes the dialog behind the caller's back.
 */
export function Modal({
  open,
  title,
  subtitle,
  onClose,
  children,
  footer,
  size = 'md',
}: ModalProps) {
  const ref = useRef<HTMLDialogElement>(null);
  const titleId = useId();

  useEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    if (open && !dialog.open) {
      dialog.showModal();
    } else if (!open && dialog.open) {
      dialog.close();
    }
  }, [open]);

  return (
    <dialog
      ref={ref}
      className={cx('dialog', 'modal', `modal-${size}`)}
      aria-labelledby={titleId}
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
    >
      <header className="modal-header">
        <div className="modal-heading">
          <h2 id={titleId} className="dialog-title">
            {title}
          </h2>
          {subtitle && <p className="modal-subtitle">{subtitle}</p>}
        </div>
        <Button variant="ghost" size="sm" icon={X} aria-label="Close" onClick={onClose} />
      </header>
      {open && <div className="modal-body">{children}</div>}
      {footer && <div className="dialog-actions">{footer}</div>}
    </dialog>
  );
}

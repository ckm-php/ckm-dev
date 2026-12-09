import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from 'react';
import { cx } from './cx';
import {
  CircleCheck,
  CircleExclamationPoint,
  Info,
  TriangleExclamationPoint,
  X,
  type IconType,
} from './icons';
import {
  addToast,
  dismissToast,
  expireToasts,
  initialToastState,
  scheduleExpiry,
  type ToastInput,
  type ToastKind,
  type ToastState,
} from './toasts';

interface ToastApi {
  /** Shows a toast and returns its id. */
  show: (input: ToastInput) => number;
  dismiss: (id: number) => void;
}

const ToastContext = createContext<ToastApi | null>(null);

const ICONS: Record<ToastKind, IconType> = {
  info: Info,
  success: CircleCheck,
  warning: TriangleExclamationPoint,
  danger: CircleExclamationPoint,
};

export function ToastProvider({ children }: { children: ReactNode }) {
  const [state, setState] = useState<ToastState>(initialToastState);

  // One timer for the next expiry, re-armed on every change.
  useEffect(
    () => scheduleExpiry(state, Date.now(), () => setState((s) => expireToasts(s, Date.now()))),
    [state],
  );

  const show = useCallback((input: ToastInput) => {
    let id = 0;
    setState((s) => {
      id = s.nextId;
      return addToast(s, input, Date.now());
    });
    return id;
  }, []);
  const dismiss = useCallback((id: number) => setState((s) => dismissToast(s, id)), []);
  const api = useMemo(() => ({ show, dismiss }), [show, dismiss]);

  return (
    <ToastContext.Provider value={api}>
      {children}
      <div className="toast-region" role="region" aria-label="Notifications">
        {state.toasts.map((t) => {
          const Icon = ICONS[t.kind];
          return (
            <div
              key={t.id}
              className={cx('toast', `toast-${t.kind}`)}
              role={t.kind === 'danger' ? 'alert' : 'status'}
            >
              <Icon size={16} className="toast-icon" aria-hidden="true" />
              <p className="toast-text">{t.text}</p>
              <button
                type="button"
                className="toast-close"
                aria-label="Dismiss"
                onClick={() => dismiss(t.id)}
              >
                <X size={14} aria-hidden="true" />
              </button>
            </div>
          );
        })}
      </div>
    </ToastContext.Provider>
  );
}

export function useToast(): ToastApi {
  const api = useContext(ToastContext);
  if (!api) throw new Error('useToast must be used inside <ToastProvider>');
  return api;
}

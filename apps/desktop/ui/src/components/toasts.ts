// Pure toast queue. The provider owns the timer; this module only decides what is shown and when
// each toast expires, so the timing can be tested without React.

export type ToastKind = 'info' | 'success' | 'warning' | 'danger';

export interface Toast {
  id: number;
  kind: ToastKind;
  text: string;
  /** Epoch ms after which the toast is removed; `null` keeps it until dismissed. */
  expiresAt: number | null;
}

export interface ToastInput {
  kind?: ToastKind;
  text: string;
  /** Lifetime in ms. Omit for the kind's default; `0` keeps the toast until dismissed. */
  durationMs?: number;
}

export interface ToastState {
  toasts: Toast[];
  nextId: number;
}

export const DEFAULT_DURATION_MS: Record<ToastKind, number> = {
  info: 4000,
  success: 4000,
  warning: 6000,
  danger: 8000,
};

/** At most this many toasts are shown; adding one more drops the oldest. */
export const MAX_TOASTS = 4;

export const initialToastState: ToastState = { toasts: [], nextId: 1 };

export function addToast(state: ToastState, input: ToastInput, now: number): ToastState {
  const kind = input.kind ?? 'info';
  const duration = input.durationMs ?? DEFAULT_DURATION_MS[kind];
  const toast: Toast = {
    id: state.nextId,
    kind,
    text: input.text,
    expiresAt: duration > 0 ? now + duration : null,
  };
  return { toasts: [...state.toasts, toast].slice(-MAX_TOASTS), nextId: state.nextId + 1 };
}

export function dismissToast(state: ToastState, id: number): ToastState {
  const toasts = state.toasts.filter((t) => t.id !== id);
  return toasts.length === state.toasts.length ? state : { ...state, toasts };
}

/** Removes every toast whose time is up at `now`. Returns the same object when nothing changed. */
export function expireToasts(state: ToastState, now: number): ToastState {
  const toasts = state.toasts.filter((t) => t.expiresAt === null || t.expiresAt > now);
  return toasts.length === state.toasts.length ? state : { ...state, toasts };
}

/** Milliseconds from `now` until the next toast expires, or `null` when none will. */
export function msUntilNextExpiry(state: ToastState, now: number): number | null {
  let next: number | null = null;
  for (const t of state.toasts) {
    if (t.expiresAt !== null && (next === null || t.expiresAt < next)) next = t.expiresAt;
  }
  return next === null ? null : Math.max(0, next - now);
}

/**
 * Arms one timer for the next expiry and calls `onExpire` when it fires. Returns a cancel
 * function. The provider re-arms after every state change.
 */
export function scheduleExpiry(state: ToastState, now: number, onExpire: () => void): () => void {
  const ms = msUntilNextExpiry(state, now);
  if (ms === null) return () => {};
  const handle = setTimeout(onExpire, ms);
  return () => clearTimeout(handle);
}

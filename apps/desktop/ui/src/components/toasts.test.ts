import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  addToast,
  DEFAULT_DURATION_MS,
  dismissToast,
  expireToasts,
  initialToastState,
  MAX_TOASTS,
  scheduleExpiry,
  type ToastState,
} from './toasts';

describe('toasts', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(1_000_000);
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('adds toasts with increasing ids and drops the oldest past the cap', () => {
    let s: ToastState = initialToastState;
    for (let i = 0; i < MAX_TOASTS + 1; i++) s = addToast(s, { text: `t${i}` }, Date.now());
    expect(s.toasts).toHaveLength(MAX_TOASTS);
    expect(s.toasts[0].text).toBe('t1');
    expect(s.toasts.map((t) => t.id)).toEqual([2, 3, 4, 5]);
  });

  it('dismisses one toast by id', () => {
    let s = addToast(initialToastState, { text: 'a' }, Date.now());
    s = addToast(s, { text: 'b' }, Date.now());
    s = dismissToast(s, 1);
    expect(s.toasts.map((t) => t.text)).toEqual(['b']);
    expect(dismissToast(s, 99)).toBe(s);
  });

  it('expires each toast after its duration through the scheduled timer', () => {
    let s = addToast(initialToastState, { kind: 'success', text: 'saved' }, Date.now());
    s = addToast(s, { kind: 'danger', text: 'failed' }, Date.now());
    s = addToast(s, { text: 'sticky', durationMs: 0 }, Date.now());

    const tick = () => {
      s = expireToasts(s, Date.now());
      scheduleExpiry(s, Date.now(), tick);
    };
    scheduleExpiry(s, Date.now(), tick);

    vi.advanceTimersByTime(DEFAULT_DURATION_MS.success - 1);
    expect(s.toasts).toHaveLength(3);
    vi.advanceTimersByTime(1);
    expect(s.toasts.map((t) => t.text)).toEqual(['failed', 'sticky']);
    vi.advanceTimersByTime(DEFAULT_DURATION_MS.danger - DEFAULT_DURATION_MS.success);
    expect(s.toasts.map((t) => t.text)).toEqual(['sticky']);
    vi.advanceTimersByTime(60_000);
    expect(s.toasts.map((t) => t.text)).toEqual(['sticky']);
  });

  it('cancels a scheduled expiry', () => {
    const onExpire = vi.fn();
    const s = addToast(initialToastState, { text: 'a' }, Date.now());
    scheduleExpiry(s, Date.now(), onExpire)();
    vi.advanceTimersByTime(DEFAULT_DURATION_MS.info);
    expect(onExpire).not.toHaveBeenCalled();
  });
});

import { describe, expect, it, vi } from 'vitest';
import type { Bridge, PasswordStatus } from '../bridge';
import { changePassword, passwordCalls } from './databasePassword';

const none: PasswordStatus = { password: false, unavailable: null };
const set: PasswordStatus = { password: true, unavailable: null };

describe('the database password tab', () => {
  it('shows what a change left, reading it again when the change fails', async () => {
    let held = none;
    let fail = false;
    const bridge = {
      postgresqlPasswordStatus: () => Promise.resolve(none),
      mysqlPasswordStatus: () => Promise.resolve(held),
      mysqlPasswordSet: () => {
        held = set;
        return fail ? Promise.reject(new Error('the check failed')) : Promise.resolve(held);
      },
    } as unknown as Bridge;
    const calls = passwordCalls(bridge, 'mysql');
    const onChange = vi.fn();
    const onDone = vi.fn();
    const onError = vi.fn();
    const change = () =>
      changePassword({
        run: async (action) => {
          await action();
        },
        action: () => calls.set('long-enough'),
        read: calls.status,
        onChange,
        onDone,
        onError,
      });

    await expect(passwordCalls(bridge, 'postgresql').status()).resolves.toEqual(none);
    await change();
    expect(onChange).toHaveBeenLastCalledWith(set);
    expect(onDone).toHaveBeenCalledTimes(1);
    expect(onError).not.toHaveBeenCalled();

    // The password is in place although the change failed.
    held = none;
    fail = true;
    onChange.mockClear();
    await change();
    expect(onError).toHaveBeenCalledTimes(1);
    expect(onDone).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledExactlyOnceWith(set);
  });
});

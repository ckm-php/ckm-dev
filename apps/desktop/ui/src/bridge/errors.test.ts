import { describe, expect, test } from 'vitest';
import { canStart, canStop, errorMessage } from './errors';

describe('errorMessage', () => {
  test('shows the message of a bridge failure', () => {
    expect(
      errorMessage({ code: 'port_in_use', message: 'nginx cannot start: port 8900 is in use' }),
    ).toBe('nginx cannot start: port 8900 is in use');
  });

  test('falls back for anything that is not a message body', () => {
    expect(errorMessage(undefined)).toBe('The app core could not be reached.');
    expect(errorMessage(null)).toBe('The app core could not be reached.');
    expect(errorMessage('boom')).toBe('The app core could not be reached.');
    expect(errorMessage({ message: '' })).toBe('The app core could not be reached.');
  });
});

describe('canStart', () => {
  test('starts a stopped or failed service only', () => {
    expect(canStart('stopped')).toBe(true);
    expect(canStart('failed')).toBe(true);
    expect(canStart('running')).toBe(false);
    expect(canStart('starting')).toBe(false);
    expect(canStart('stopping')).toBe(false);
  });
});

describe('canStop', () => {
  test('stops a running or starting service only', () => {
    expect(canStop('running')).toBe(true);
    expect(canStop('starting')).toBe(true);
    expect(canStop('stopped')).toBe(false);
    expect(canStop('failed')).toBe(false);
  });
});

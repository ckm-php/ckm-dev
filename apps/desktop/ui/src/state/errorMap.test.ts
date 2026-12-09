import { describe, expect, it } from 'vitest';
import { mapError } from './errorMap';

describe('mapError', () => {
  it('uses the short text of a known code and keeps the full message as details', () => {
    expect(
      mapError({ code: 'supervisor_unavailable', message: 'no supervisor answers at /run/x.sock' }),
    ).toEqual({
      text: 'The CK Dev engine is not running.',
      details: 'no CK Dev engine answers at /run/x.sock',
    });
  });

  it('shortens an unknown message to its first clause', () => {
    expect(mapError(new Error('nginx 1.30.8-ck1 is selected; use another version first'))).toEqual({
      text: 'Nginx 1.30.8-ck1 is selected.',
      details: 'nginx 1.30.8-ck1 is selected; use another version first',
    });
  });

  it('never shows the word supervisor', () => {
    const mapped = mapError({
      code: 'internal',
      message: 'the supervisor did not answer after the restart; try again',
    });
    expect(mapped.text).toBe('The CK Dev engine did not answer after the restart.');
    expect(`${mapped.text} ${mapped.details}`).not.toMatch(/supervisor/i);
  });

  it('cuts a very long message', () => {
    const mapped = mapError({ code: 'internal', message: 'x'.repeat(300) });
    expect(mapped.text.length).toBeLessThanOrEqual(120);
    expect(mapped.text.endsWith('…')).toBe(true);
    expect(mapped.details).toHaveLength(300);
  });

  it('falls back when nothing readable crossed the bridge', () => {
    expect(mapError(undefined).text).toBe('The app core could not be reached.');
  });
});

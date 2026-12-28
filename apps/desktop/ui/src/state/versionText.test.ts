import { describe, expect, it } from 'vitest';
import { changeHeading, changesWithNotes, updateLabel, versionText } from './versionText';

describe('versionText', () => {
  it('hides the build tag and leaves other versions alone', () => {
    expect(versionText('8.5.13-ck1')).toBe('8.5.13');
    expect(versionText('8.4.13.1-ck12')).toBe('8.4.13.1');
    expect(versionText('1.30.8')).toBe('1.30.8');
    expect(versionText('8.5.13-20261227-01')).toBe('8.5.13');
    expect(versionText('8.4.13.1-20261227-12')).toBe('8.4.13.1');
    expect(versionText('8.5.13-20261327-01')).toBe('8.5.13-20261327-01');
    expect(versionText('8.5.13-20261227-00')).toBe('8.5.13-20261227-00');
    expect(versionText('8.5.13-ck0')).toBe('8.5.13-ck0');
    expect(versionText('8.5.13-ck01')).toBe('8.5.13-ck01');
  });
});

describe('updateLabel', () => {
  it('names the new upstream version, or the new build from its newest change', () => {
    const change = (build: string) => ({ version: '', upstream: '', build, notes: null });
    expect(updateLabel({ kind: 'upstream', newest: '8.5.14-ck1', changes: [change('1')] })).toBe(
      'Update to 8.5.14',
    );
    expect(updateLabel({ kind: 'rebuild', newest: '1.30.8-ck2', changes: [change('2')] })).toBe(
      'Update (build 2)',
    );
    expect(
      updateLabel({
        kind: 'rebuild',
        newest: '8.5.13-20261227-02',
        changes: [change('2026-12-27 #2')],
      }),
    ).toBe('Update (build 2026-12-27 #2)');
    expect(updateLabel({ kind: 'rebuild', newest: '1.30.8-ck2', changes: [] })).toBe(
      'Update (new build)',
    );
  });
});

describe('change notes', () => {
  it('heads a rebuild with its build label', () => {
    expect(changeHeading({ upstream: '8.5.14', build: '1', rebuild: false })).toBe('8.5.14');
    expect(changeHeading({ upstream: '8.5.13', build: '2', rebuild: true })).toBe(
      '8.5.13 (build 2)',
    );
    expect(changeHeading({ upstream: '8.5.13', build: '2026-12-27', rebuild: true })).toBe(
      '8.5.13 (build 2026-12-27)',
    );
  });

  it('keeps only changes with notes, so none means the fixed sentence', () => {
    const changes = [
      { version: '8.5.15-ck1', upstream: '8.5.15', build: '1', notes: '  ' },
      { version: '8.5.14-ck1', upstream: '8.5.14', build: '1', notes: 'Fixes.' },
      { version: '8.5.13-ck2', upstream: '8.5.13', build: '2', notes: null },
    ];
    expect(changesWithNotes(changes).map((change) => change.version)).toEqual(['8.5.14-ck1']);
    expect(changesWithNotes([])).toEqual([]);
  });
});

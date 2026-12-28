import { describe, expect, it } from 'vitest';
import type { AppUpdate, AppUpdatePhase } from '../bridge';
import { SERVICES_PAUSE, appUpdateView, displayVersion, sizeText } from './appUpdateView';

function offer(phase: AppUpdatePhase, extra: Partial<AppUpdate> = {}): AppUpdate {
  return {
    version: '0.3.0',
    url: 'https://github.com/ckm-php/ckm-dev/releases/tag/v0.3.0',
    notes: 'CK Dev 0.3.0\n\n- Fixes.',
    size: 11_450_168,
    can_install: true,
    phase,
    error: null,
    ...extra,
  };
}

describe('sizeText', () => {
  it('reads megabytes with one decimal and small files in kilobytes', () => {
    expect(sizeText(11_450_168)).toBe('11.5 MB');
    expect(sizeText(840_000)).toBe('840 kB');
    expect(sizeText(12)).toBe('1 kB');
  });
});

describe('displayVersion', () => {
  it('pads a plain version and leaves anything else alone', () => {
    const cases = [
      ['1.0.1', '1.00.001'],
      ['1.1.0', '1.01.000'],
      ['2.0.0', '2.00.000'],
      ['1.100.1000', '1.100.1000'],
      ['0.0.0-mock', '0.0.0-mock'],
      ['1.0', '1.0'],
      ['1..0', '1..0'],
    ] as const;
    for (const [version, shown] of cases) expect(displayVersion(version)).toBe(shown);
  });
});

describe('appUpdateView', () => {
  it('says up to date and offers nothing without an update', () => {
    const view = appUpdateView(null);
    expect(view.title).toBe('CK Dev is up to date');
    expect(view.install).toBeNull();
    expect(view.releasePage).toBe(false);
    expect(view.working).toBe(false);
  });

  it('says the version is the latest, or why the check failed and when one last worked', () => {
    const checkedAt = new Date(2026, 11, 27, 14, 5).getTime();
    const latest = appUpdateView(null, { version: '1.0.0', checkedAt, error: null });
    expect(latest.title).toBe('CK Dev 1.00.000 is the latest version · checked 14:05');
    expect(latest.error).toBeNull();

    const failed = appUpdateView(null, { version: '1.0.0', checkedAt, error: 'no network' });
    expect(failed.title).toBe('Could not check for updates');
    expect(failed.detail).toBe('Last checked 14:05');
    expect(failed.error).toBe('no network');

    const never = appUpdateView(null, { version: '1.0.0', checkedAt: null, error: 'no network' });
    expect(never.detail).toBeNull();
    const pending = appUpdateView(null, { version: '1.0.0', checkedAt: null, error: null });
    expect(pending.title).toBe('Checking for updates…');
  });

  it('shows the notes, the size and the services pause before Update', () => {
    const view = appUpdateView(offer('available'));
    expect(view.title).toBe('CK Dev 0.03.000 is available');
    expect(view.install).toBe('Update');
    expect(view.notes).toBe('CK Dev 0.3.0\n\n- Fixes.');
    expect(view.detail).toContain('11.5 MB');
    expect(view.detail).toContain(SERVICES_PAUSE);
    expect(view.releasePage).toBe(false);
  });

  it('offers only the release page when the window cannot install', () => {
    const view = appUpdateView(offer('available', { can_install: false }));
    expect(view.install).toBeNull();
    expect(view.releasePage).toBe(true);
    expect(view.notes).not.toBeNull();
  });

  it('shows a running step with no buttons', () => {
    for (const phase of ['downloading', 'password', 'installing'] as const) {
      const view = appUpdateView(offer(phase));
      expect(view.working).toBe(true);
      expect(view.install).toBeNull();
      expect(view.releasePage).toBe(false);
      expect(view.error).toBeNull();
    }
    expect(appUpdateView(offer('password')).title).toBe('Waiting for your password');
    expect(appUpdateView(offer('installing')).detail).toContain(SERVICES_PAUSE);
  });

  it('reopens after the install, or says to open CK Dev again when it could not', () => {
    const reopening = appUpdateView(offer('installed'));
    expect(reopening.working).toBe(true);
    expect(reopening.error).toBeNull();

    const reason = 'CK Dev 0.3.0 is installed, but it could not reopen; open CK Dev again';
    const stuck = appUpdateView(offer('installed', { error: reason }));
    expect(stuck.working).toBe(false);
    expect(stuck.error).toBe(reason);
    expect(stuck.detail).toBe('Open CK Dev again from the menu to start the new version.');
    expect(stuck.install).toBeNull();
  });

  it('shows why it failed with Try again and the release page', () => {
    const reason = 'apt-get could not install CK Dev 0.3.0 (exit 100)';
    const view = appUpdateView(offer('failed', { error: reason }));
    expect(view.title).toBe('CK Dev 0.03.000 was not installed');
    expect(view.error).toBe(reason);
    expect(view.install).toBe('Try again');
    expect(view.releasePage).toBe(true);
    expect(view.working).toBe(false);

    const outside = appUpdateView(offer('failed', { error: reason, can_install: false }));
    expect(outside.install).toBeNull();
    expect(outside.releasePage).toBe(true);
  });
});

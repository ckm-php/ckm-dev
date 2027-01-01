import { describe, expect, test } from 'vitest';
import type { TrustInfo } from '../bridge';
import {
  certificateText,
  hostsDetail,
  integrationLine,
  integrationPill,
  integrationState,
  repairLabel,
  runRepair,
  trustDetails,
  trustLine,
  trustNeedDetail,
} from './repairText';

function trust(status: string, nss: [string, string][] = [], firefox = [0, 0]): TrustInfo {
  return {
    status,
    ca_key_missing: false,
    stores: {
      system: status,
      nss: nss.map(([label, storeStatus]) => ({ label, status: storeStatus })),
      firefox_profiles: { profiles: firefox[0], trusted: firefox[1], unreadable: 0 },
    },
  };
}

describe('the hosts and CA status', () => {
  test('is Ready only when both are current, and waits for both reads', () => {
    expect(integrationState('current', trust('current'))).toBe('ready');
    expect(integrationState('needs_sync', trust('current'))).toBe('needs_repair');
    expect(integrationState('current', trust('not_installed'))).toBe('needs_repair');
    expect(integrationState(null, trust('current'))).toBe('checking');
    expect(integrationState('current', null)).toBe('checking');
    expect(integrationPill('ready').label).toBe('Ready');
    expect(integrationPill('needs_repair').label).toBe('Needs repair');
    expect(integrationLine('needs_repair')).toContain('Repair');
  });

  test('offers Repair HTTPS only while the CA key is gone, and repairs with it', async () => {
    const calls: string[] = [];
    const done = { hosts: 'current', trust: 'synced', elevated: true, failed: [] };
    const bridge = {
      systemSetup: async () => {
        calls.push('systemSetup');
        return done;
      },
      repairHttps: async () => {
        calls.push('repairHttps');
        return done;
      },
    };
    const lost = { ...trust('current'), ca_key_missing: true };
    expect(integrationState('current', lost)).toBe('needs_repair');
    expect(repairLabel(lost)).toBe('Repair HTTPS');
    expect(repairLabel(trust('current'))).toBe('Repair');
    await runRepair(bridge, lost);
    await runRepair(bridge, trust('needs_sync'));
    expect(calls).toEqual(['repairHttps', 'systemSetup']);
  });

  test('asks for no repair of a CA that no site needs yet, while the hosts file still counts', () => {
    const notNeeded: TrustInfo = { ...trust('not_installed'), status: 'not_needed' };
    expect(integrationState('current', notNeeded)).toBe('ready');
    expect(integrationState('needs_sync', notNeeded)).toBe('needs_repair');
    expect(integrationLine('ready', notNeeded)).not.toContain('HTTPS too');
    expect(integrationLine('ready', trust('current'))).toContain('HTTPS too');
    expect(trustNeedDetail(notNeeded)).toEqual(['Local CA: not needed until a site uses HTTPS']);
    expect(trustNeedDetail(trust('not_installed'))).toEqual([]);
    expect(trustLine(notNeeded)).toContain('Settings');
  });

  test('lists each store on its own line, in short words', () => {
    expect(hostsDetail('current')).toBe('Hosts file: up to date');
    expect(hostsDetail('needs_sync')).toBe('Hosts file: needs repair');
    expect(
      trustDetails(
        trust(
          'needs_sync',
          [
            ['browsers', 'current'],
            ['snap:chromium', 'unknown'],
          ],
          [2, 1],
        ),
      ),
    ).toEqual([
      'System store: needs repair',
      'Browsers: trusted',
      'Snap:chromium: cannot be read',
      'Firefox: 1 of 2 profiles trusted',
    ]);
    expect(trustDetails(trust('not_installed'))).toEqual([
      'System store: not trusted',
      'Firefox: no profile found',
    ]);
  });

  test('puts the reason a Repair left a store unchanged on its line', () => {
    const failed = [
      { store: 'snap:chromium', reason: 'it is a symbolic link' },
      { store: 'snap:firefox (aaaa.default)', reason: 'Firefox is open — close it and try again' },
      { store: 'snap:firefox (bbbb.work)', reason: 'Firefox is open — close it and try again' },
      { store: 'snap and flatpak browsers', reason: 'cannot list ~/snap' },
    ];
    expect(
      trustDetails(
        trust(
          'needs_sync',
          [
            ['browsers', 'current'],
            ['snap:chromium', 'unknown'],
          ],
          [2, 0],
        ),
        failed,
      ),
    ).toEqual([
      'System store: needs repair',
      'Browsers: trusted',
      'Snap:chromium: cannot be read — it is a symbolic link',
      'Firefox: 0 of 2 profiles trusted — Firefox is open — close it and try again',
      'Snap and flatpak browsers: cannot list ~/snap',
    ]);
  });

  test('gives the SSL tab one trust line', () => {
    expect(trustLine(null)).toBe('Checking…');
    expect(trustLine(trust('current'))).toBe('Trusted by this computer and your browsers.');
    expect(trustLine(trust('not_installed'))).toContain('Settings');
  });

  test('dates the certificate, or says when it is made', () => {
    const now = Date.UTC(2026, 11, 9);
    expect(certificateText(null, now)).toBe('Made at the next start.');
    expect(certificateText(Date.UTC(2028, 11, 6) / 1000, now)).toBe('Expires 2028-12-06.');
    expect(certificateText(Date.UTC(2025, 0, 2) / 1000, now)).toBe('Expired 2025-01-02.');
  });
});

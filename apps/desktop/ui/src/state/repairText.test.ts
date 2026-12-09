import { describe, expect, test } from 'vitest';
import type { TrustInfo } from '../bridge';
import {
  certificateText,
  hostsDetail,
  integrationLine,
  integrationPill,
  integrationState,
  trustDetails,
  trustLine,
} from './repairText';

function trust(status: string, nss: [string, string][] = [], firefox = [0, 0]): TrustInfo {
  return {
    status,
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

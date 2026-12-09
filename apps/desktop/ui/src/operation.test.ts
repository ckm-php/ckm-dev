import { describe, expect, test } from 'vitest';
import {
  applyLines,
  catalogAgeText,
  certificateExpiryText,
  formatElapsed,
  operationLabel,
  runtimeRowAction,
  siteLineText,
  syncStatusLine,
  trustRemovable,
  trustResultText,
  trustStoreText,
  trustSummaryText,
  updateNotice,
} from './operation';

describe('operationLabel', () => {
  test('names the action and its exact target', () => {
    expect(operationLabel('Installing', 'php', '8.5.13-ck1')).toBe('Installing php 8.5.13-ck1…');
    expect(operationLabel('Removing', 'nginx', '1.30.8-ck1')).toBe('Removing nginx 1.30.8-ck1…');
  });
});

describe('formatElapsed', () => {
  test('counts seconds under a minute', () => {
    expect(formatElapsed(0)).toBe('0 s');
    expect(formatElapsed(34)).toBe('34 s');
    expect(formatElapsed(59.9)).toBe('59 s');
  });

  test('switches to minutes and zero-padded seconds', () => {
    expect(formatElapsed(60)).toBe('1 m 00 s');
    expect(formatElapsed(65)).toBe('1 m 05 s');
    expect(formatElapsed(305)).toBe('5 m 05 s');
  });

  test('never shows a negative time', () => {
    expect(formatElapsed(-3)).toBe('0 s');
  });
});

describe('siteLineText', () => {
  test('names the line plainly when it is installed', () => {
    expect(siteLineText({ php_line: '8.5', php_installed: true })).toBe('PHP 8.5');
  });

  test('warns about the 503 when the line is missing', () => {
    expect(siteLineText({ php_line: '8.2', php_installed: false })).toBe(
      'PHP 8.2 (not installed; the site answers 503)',
    );
  });
});

describe('syncStatusLine', () => {
  test('words every hosts status', () => {
    expect(syncStatusLine('hosts', 'current')).toContain('current block');
    expect(syncStatusLine('hosts', 'synced')).toContain('now holds');
    expect(syncStatusLine('hosts', 'needs_sync')).toContain('needs a sync');
    expect(syncStatusLine('hosts', 'anything_else')).toContain('broken');
  });

  test('words every trust status', () => {
    expect(syncStatusLine('trust', 'current')).toContain('HTTPS on 8443 works');
    expect(syncStatusLine('trust', 'synced')).toContain('reopen any browser');
    expect(syncStatusLine('trust', 'removed')).toContain('browser stores');
    expect(syncStatusLine('trust', 'not_installed')).toContain('not trusted yet');
  });
});

describe('the catalog wording', () => {
  test('the age line counts minutes and hours', () => {
    expect(catalogAgeText(null)).toBe('not fetched yet');
    expect(catalogAgeText(30)).toBe('under a minute old');
    expect(catalogAgeText(60)).toBe('1 minute old');
    expect(catalogAgeText(125)).toBe('2 minutes old');
    expect(catalogAgeText(7200)).toBe('2 hours old');
  });

  test('an update notice names the version and the action', () => {
    expect(
      updateNotice({
        name: 'nginx',
        installed: '1.30.8-ck1',
        newest: '1.30.8-ck2',
        newest_installed: false,
      }),
    ).toBe('nginx 1.30.8-ck2 is available — Update');
    expect(
      updateNotice({
        name: 'php',
        installed: '8.5.12-ck1',
        newest: '8.5.13-ck1',
        newest_installed: true,
      }),
    ).toBe('php 8.5.13-ck1 is available — Update');
  });
});

describe('applyLines', () => {
  test('says what came back and never hides a failure', () => {
    expect(
      applyLines({
        supervisor_was_running: false,
        restarted: [],
        failed: [],
        services: [],
      }),
    ).toEqual(['CK Dev engine: started']);
    expect(
      applyLines({
        supervisor_was_running: true,
        restarted: [],
        failed: [],
        services: [],
      }),
    ).toEqual(['CK Dev engine: restarted; nothing was running']);
    expect(
      applyLines({
        supervisor_was_running: true,
        restarted: ['nginx', 'php-8-5'],
        failed: [],
        services: [],
      }),
    ).toEqual(['CK Dev engine: restarted; back: nginx, php-8-5']);
    expect(
      applyLines({
        supervisor_was_running: true,
        restarted: ['nginx', 'php-8-5'],
        failed: [{ service: 'php-8-5', reason: 'php-8-5 failed to start: it exited' }],
        services: [],
      }),
    ).toEqual([
      'CK Dev engine: restarted; back: nginx',
      'Could not bring back php-8-5: php-8-5 failed to start: it exited',
    ]);
    expect(
      applyLines({
        supervisor_was_running: true,
        restarted: ['nginx'],
        failed: [{ service: 'nginx', reason: 'nginx failed to start: port 8900 is in use' }],
        services: [],
      })[0],
    ).toBe('CK Dev engine: restarted; nothing came back');
  });
});

describe('runtimeRowAction', () => {
  const row = (name: string, version: string, installed: boolean, selected: boolean) => ({
    name,
    version,
    installed,
    selected,
  });
  const rows = [
    row('php', '8.5.13-ck1', false, false),
    row('php', '8.5.12-ck1', true, true),
    row('php', '8.4.11-ck1', true, false),
    row('php', '8.4.10-ck1', true, true),
    row('php', '8.3.20-ck1', false, false),
    row('nginx', '1.30.8-ck2', false, false),
    row('nginx', '1.30.8-ck1', true, true),
    row('nginx', '1.30.7-ck1', false, false),
    row('mysql', '8.4.13.1-ck1', false, false),
  ];
  const updates = [
    { name: 'php', installed: '8.5.12-ck1', newest: '8.5.13-ck1', newest_installed: false },
    { name: 'php', installed: '8.4.10-ck1', newest: '8.4.11-ck1', newest_installed: true },
  ];
  const action = (name: string, version: string, list = updates) =>
    runtimeRowAction(
      rows.find((r) => r.name === name && r.version === version)!,
      list,
      rows,
    );

  const update = (version: string) => ({ kind: 'update', version });
  const install = (version: string) => ({ kind: 'install', version });

  test('an update target is an Update, on disk or not, on its own PHP line', () => {
    expect(action('php', '8.5.13-ck1')).toEqual(update('8.5.13-ck1'));
    expect(action('php', '8.4.11-ck1')).toEqual(update('8.4.11-ck1'));
  });

  test('the selected installed row updates to the newest, so Installed shows it', () => {
    const notices = [
      ...updates,
      { name: 'nginx', installed: '1.30.8-ck1', newest: '1.30.8-ck2', newest_installed: false },
      { name: 'mysql', installed: '8.4.12.1-ck1', newest: '8.4.13.1-ck1', newest_installed: false },
    ];
    const withMysql = [...rows, row('mysql', '8.4.12.1-ck1', true, true)];
    const on = (name: string, version: string) =>
      runtimeRowAction(
        withMysql.find((r) => r.name === name && r.version === version)!,
        notices,
        withMysql,
      );
    expect(on('nginx', '1.30.8-ck1')).toEqual(update('1.30.8-ck2'));
    expect(on('mysql', '8.4.12.1-ck1')).toEqual(update('8.4.13.1-ck1'));
    expect(on('php', '8.5.12-ck1')).toEqual(update('8.5.13-ck1'));
    expect(on('php', '8.4.10-ck1')).toEqual(update('8.4.11-ck1'));
  });

  test('an empty slot installs: a new PHP line, a runtime not on disk', () => {
    expect(action('php', '8.3.20-ck1')).toEqual(install('8.3.20-ck1'));
    expect(action('mysql', '8.4.13.1-ck1')).toEqual(install('8.4.13.1-ck1'));
  });

  test('a taken slot never offers Install: newer updates, older has no action', () => {
    expect(action('nginx', '1.30.8-ck2', [])).toEqual(update('1.30.8-ck2'));
    expect(action('nginx', '1.30.7-ck1', [])).toBeNull();
    expect(action('php', '8.5.13-ck1', [])).toEqual(update('8.5.13-ck1'));
  });

  test('installed rows outside an update have no action', () => {
    expect(action('nginx', '1.30.8-ck1')).toBeNull();
    expect(action('php', '8.4.11-ck1', [])).toBeNull();
  });
});

describe('certificateExpiryText', () => {
  const now = Date.UTC(2026, 11, 8);
  test('shows the real date, and honest absence and expiry', () => {
    expect(certificateExpiryText(null, now)).toBe('no certificate yet');
    expect(certificateExpiryText(Date.UTC(2028, 11, 6) / 1000, now)).toBe(
      'certificate expires 2028-12-06',
    );
    expect(certificateExpiryText(Date.UTC(2025, 0, 2) / 1000, now)).toBe(
      'certificate expired 2025-01-02',
    );
  });
});

describe('trustStoreText', () => {
  const stores = {
    system: 'current',
    nss: [
      { label: 'browsers', status: 'current' },
      { label: 'snap:brave', status: 'not_installed' },
    ],
    firefox_profiles: { profiles: 2, trusted: 1, unreadable: 0 },
  };

  test('names every store on its own line', () => {
    expect(trustStoreText(stores)).toBe(
      'system store: current · browsers: current · snap:brave: not installed · Firefox: 1 of 2 profile(s) trust the CA',
    );
    expect(
      trustStoreText({
        system: 'not_installed',
        nss: [{ label: 'browsers', status: 'not_installed' }],
        firefox_profiles: { profiles: 0, trusted: 0, unreadable: 0 },
      }),
    ).toBe('system store: not installed · browsers: not installed · Firefox: no profile found');
  });

  test('the sentence says what is trusted where', () => {
    expect(trustSummaryText(stores)).toBe(
      'The CA is trusted in some stores, but not in snap:brave and Firefox.',
    );
    expect(
      trustSummaryText({
        system: 'current',
        nss: [
          { label: 'browsers', status: 'current' },
          { label: 'snap:brave', status: 'current' },
        ],
        firefox_profiles: { profiles: 0, trusted: 0, unreadable: 0 },
      }),
    ).toBe('The CA is trusted in the system store and every browser store.');
    expect(
      trustSummaryText({
        system: 'not_installed',
        nss: [{ label: 'browsers', status: 'current' }],
        firefox_profiles: { profiles: 1, trusted: 1, unreadable: 0 },
      }),
    ).toBe('The CA is trusted in some stores, but not in the system store.');
    expect(
      trustSummaryText({
        system: 'not_installed',
        nss: [{ label: 'browsers', status: 'not_installed' }],
        firefox_profiles: { profiles: 0, trusted: 0, unreadable: 0 },
      }),
    ).toBe('The CA is not trusted yet in the system store and your browsers.');
  });
});

describe('trustRemovable', () => {
  const info = (
    system: string,
    nss: string[],
    trusted: number,
  ): Parameters<typeof trustRemovable>[0] => ({
    status: 'needs_sync',
    stores: {
      system,
      nss: nss.map((status, index) => ({ label: `store-${index}`, status })),
      firefox_profiles: { profiles: 2, trusted, unreadable: 0 },
    },
  });

  test('offers removal whenever any store holds the CA', () => {
    expect(trustRemovable(null)).toBe(false);
    expect(trustRemovable(info('not_installed', ['not_installed', 'unknown'], 0))).toBe(false);
    expect(trustRemovable(info('needs_sync', ['not_installed'], 0))).toBe(true);
    expect(trustRemovable(info('not_installed', ['not_installed', 'current'], 0))).toBe(true);
    expect(trustRemovable(info('not_installed', ['needs_sync'], 0))).toBe(true);
    expect(trustRemovable(info('not_installed', [], 1))).toBe(true);
  });
});

describe('trustResultText', () => {
  test('names every store that could not be changed', () => {
    expect(trustResultText({ status: 'synced' })).toBe(syncStatusLine('trust', 'synced'));
    expect(
      trustResultText({
        status: 'synced',
        failed: [{ store: 'snap:brave', reason: 'it is a symbolic link' }],
      }),
    ).toBe(`${syncStatusLine('trust', 'synced')} Not changed: snap:brave: it is a symbolic link`);
  });
});

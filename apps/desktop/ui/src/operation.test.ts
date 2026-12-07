import { describe, expect, test } from 'vitest';
import { formatElapsed, operationLabel, siteLineText, syncStatusLine } from './operation';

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
    expect(syncStatusLine('trust', 'current')).toContain('HTTPS on 8443 is trusted');
    expect(syncStatusLine('trust', 'synced')).toContain('now holds');
    expect(syncStatusLine('trust', 'removed')).toContain('out of the system store');
    expect(syncStatusLine('trust', 'not_installed')).toContain('does not hold');
  });
});

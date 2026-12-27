import { describe, expect, it } from 'vitest';
import type { CatalogRow, CatalogUpdate } from '../bridge';
import {
  chosenPhpLine,
  connectionLines,
  groupSlots,
  navGroupOf,
  phpLines,
  runtimeSlots,
  slotTitle,
  splitInstalled,
  updateCounts,
} from './runtimeGroups';

const row = (name: string, version: string, installed = false, selected = false): CatalogRow => {
  const match = /^(.*)-ck(\d+)$/.exec(version);
  return {
    name,
    version,
    upstream: match?.[1] ?? version,
    build: match ? Number(match[2]) : null,
    license: 'MIT',
    notes: null,
    installed,
    selected,
  };
};

const rows = [
  row('nginx', '1.30.8-ck2'),
  row('nginx', '1.30.8-ck1', true, true),
  row('php', '8.4.20-ck1'),
  row('php', '8.5.14-ck1'),
  row('php', '8.5.13-ck1', true, true),
  row('php', '8.5.12-ck1', true),
  row('mysql', '8.4.13.1-ck1'),
];

const updates: CatalogUpdate[] = [
  {
    name: 'nginx',
    installed: '1.30.8-ck1',
    newest: '1.30.8-ck2',
    newest_installed: false,
    kind: 'rebuild',
    changes: [{ version: '1.30.8-ck2', upstream: '1.30.8', build: 2, notes: null }],
  },
  {
    name: 'php',
    installed: '8.5.13-ck1',
    newest: '8.5.14-ck1',
    newest_installed: false,
    kind: 'upstream',
    changes: [{ version: '8.5.14-ck1', upstream: '8.5.14', build: 1, notes: 'Fixes.' }],
  },
];

describe('runtimeSlots', () => {
  const slots = runtimeSlots(rows, updates);
  const slot = (id: string) => slots.find((item) => item.slot === id);

  it('gives one row per slot, PHP lines newest first, then Nginx and MySQL', () => {
    expect(slots.map((item) => [item.slot, item.title])).toEqual([
      ['php-8-5', 'PHP 8.5'],
      ['php-8-4', 'PHP 8.4'],
      ['nginx', 'Nginx'],
      ['mysql', 'MySQL'],
    ]);
  });

  it('offers Update from the notice for the version in use, and keeps old patches aside', () => {
    const php = slot('php-8-5');
    expect(php?.current?.version).toBe('8.5.13-ck1');
    expect(php?.action).toEqual({ kind: 'update', update: updates[1] });
    expect(php?.leftovers.map((item) => item.version)).toEqual(['8.5.12-ck1']);
  });

  it('offers a rebuild as an update too', () => {
    const action = slot('nginx')?.action;
    expect(action?.kind === 'update' && action.update.kind).toBe('rebuild');
  });

  it('installs the newest version into an empty slot', () => {
    expect(slot('php-8-4')?.action).toEqual({ kind: 'install', version: '8.4.20-ck1' });
    expect(slot('mysql')?.current).toBeNull();
  });

  it('offers nothing but Settings when the version in use has no update', () => {
    expect(runtimeSlots(rows, []).find((item) => item.slot === 'nginx')?.action).toBeNull();
  });

  it('names a service from its id alone', () => {
    expect(['php-8-5', 'mysql', 'valkey', 'mailpit', 'something'].map(slotTitle)).toEqual([
      'PHP 8.5',
      'MySQL',
      'Redis (Valkey)',
      'Mailpit',
      'something',
    ]);
  });

  it('puts Valkey and Mailpit after MySQL', () => {
    const all = runtimeSlots(
      [row('mailpit', '1.35.1-ck1'), row('valkey', '9.2.2-ck1'), ...rows],
      updates,
    );
    expect(all.slice(-3).map((item) => [item.slot, item.title, item.description])).toEqual([
      ['mysql', 'MySQL', 'The database server for your sites.'],
      ['valkey', 'Redis (Valkey)', 'Redis-compatible cache and queue server.'],
      ['mailpit', 'Mailpit', 'Catches the mail your sites send.'],
    ]);
  });

  it('puts phpMyAdmin and Composer last, as tool rows', () => {
    const all = runtimeSlots(
      [
        row('composer', '2.11.4-ck1', true, true),
        row('phpmyadmin', '5.2.3-ck1'),
        row('mailpit', '1.35.1-ck1'),
        ...rows,
      ],
      updates,
    );
    expect(
      all.slice(-3).map((item) => [item.slot, item.kind, item.title, item.description]),
    ).toEqual([
      ['mailpit', 'service', 'Mailpit', 'Catches the mail your sites send.'],
      ['phpmyadmin', 'tool', 'phpMyAdmin', 'Manage your MySQL databases in the browser.'],
      ['composer', 'tool', 'Composer', 'PHP’s dependency manager.'],
    ]);
    expect(all.find((item) => item.slot === 'composer')?.current?.version).toBe('2.11.4-ck1');
    expect(all.find((item) => item.slot === 'nginx')?.kind).toBe('service');
  });

  it('gives Valkey, Mailpit and MySQL the lines an app’s .env needs, and nothing to the rest', () => {
    expect(connectionLines('valkey')).toEqual([
      'REDIS_HOST=127.0.0.1',
      'REDIS_PORT=16379',
      'REDIS_CLIENT=phpredis',
    ]);
    expect(connectionLines('mailpit')).toEqual([
      'MAIL_MAILER=smtp',
      'MAIL_HOST=127.0.0.1',
      'MAIL_PORT=11025',
    ]);
    expect(connectionLines('mysql')).toEqual([
      'DB_CONNECTION=mysql',
      'DB_HOST=127.0.0.1',
      'DB_PORT=13306',
      'DB_USERNAME=root',
      'DB_PASSWORD=',
    ]);
    expect(connectionLines('nginx')).toEqual([]);
  });
});

describe('sidebar groups', () => {
  it('puts PHP, the database pair and Mailpit on their own items, the rest under Runtimes', () => {
    expect(
      ['php', 'mysql', 'phpmyadmin', 'mailpit', 'nginx', 'valkey', 'composer', 'node'].map(
        navGroupOf,
      ),
    ).toEqual([
      'php',
      'database',
      'database',
      'mail',
      'runtimes',
      'runtimes',
      'runtimes',
      'runtimes',
    ]);
  });

  it('counts each item’s updates for its badge', () => {
    expect(updateCounts(updates)).toEqual({ php: 1, database: 0, mail: 0, runtimes: 1 });
    expect(updateCounts([{ name: 'mysql' }, { name: 'phpmyadmin' }, { name: 'mailpit' }])).toEqual({
      php: 0,
      database: 2,
      mail: 1,
      runtimes: 0,
    });
    expect(updateCounts([])).toEqual({ php: 0, database: 0, mail: 0, runtimes: 0 });
  });

  it('splits one item’s slots into installed and available', () => {
    const slots = runtimeSlots(rows, updates);
    expect(groupSlots(slots, 'php').map((item) => item.slot)).toEqual(['php-8-5', 'php-8-4']);
    const { installed, available } = splitInstalled(groupSlots(slots, 'runtimes'));
    expect(installed.map((item) => item.slot)).toEqual(['nginx']);
    expect(available).toEqual([]);
    expect(
      splitInstalled(groupSlots(slots, 'database')).available.map((item) => item.slot),
    ).toEqual(['mysql']);
  });
});

describe('phpLines', () => {
  const lines = phpLines(
    runtimeSlots([...rows, row('php', '8.3.30-ck1', true, true), row('php', '8.6.0-ck1')], updates),
    [{ php_line: '8.5' }, { php_line: '8.5' }, { php_line: '8.3' }, { php_line: '7.4' }],
  );

  it('lists installed lines first, each group newest first, with each line’s site count', () => {
    expect(lines.map((item) => [item.line, item.slot.current !== null, item.sites])).toEqual([
      ['8.5', true, 2],
      ['8.3', true, 1],
      ['8.6', false, 0],
      ['8.4', false, 0],
    ]);
  });

  it('shows the requested line when it is installed, else the newest installed one', () => {
    expect(chosenPhpLine(lines, '8.3')).toBe('8.3');
    expect(chosenPhpLine(lines, null)).toBe('8.5');
    // A line the catalog offers but that is not installed has nothing to show yet.
    expect(chosenPhpLine(lines, '8.4')).toBe('8.5');
    expect(chosenPhpLine(lines, '7.4')).toBe('8.5');
    expect(chosenPhpLine(phpLines(runtimeSlots([row('php', '8.4.20-ck1')], []), []), null)).toBe(
      null,
    );
  });
});

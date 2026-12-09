import { describe, expect, it } from 'vitest';
import type { CatalogRow, CatalogUpdate } from '../bridge';
import { filterCounts, filterSlots, runtimeSlots } from './runtimeGroups';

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

  it('filters and counts slots', () => {
    expect(filterSlots(slots, 'installed').map((item) => item.slot)).toEqual(['php-8-5', 'nginx']);
    expect(filterCounts(slots)).toEqual({ installed: 2, all: 4 });
  });
});

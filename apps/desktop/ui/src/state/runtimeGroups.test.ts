import { describe, expect, it } from 'vitest';
import type { CatalogRow } from '../bridge';
import { filterCounts, groupRuntimes } from './runtimeGroups';

const row = (name: string, version: string, installed = false, selected = false): CatalogRow => ({
  name,
  version,
  license: 'MIT',
  installed,
  selected,
});

const rows = [
  row('nginx', '1.30.8-ck2'),
  row('nginx', '1.30.8-ck1', true, true),
  row('php', '8.5.13-ck1', true, true),
  row('mysql', '8.4.13.1-ck1'),
];

describe('groupRuntimes', () => {
  it('groups every row by name in catalog order under All', () => {
    const groups = groupRuntimes(rows, 'all');
    expect(groups.map((g) => g.name)).toEqual(['nginx', 'php', 'mysql']);
    expect(groups[0]?.rows.map((r) => r.version)).toEqual(['1.30.8-ck2', '1.30.8-ck1']);
    expect(groups[0]?.selected).toBe('1.30.8-ck1');
    expect(groups[2]?.selected).toBeNull();
  });

  it('keeps only installed rows and drops empty runtimes under Installed', () => {
    const groups = groupRuntimes(rows, 'installed');
    expect(groups.map((g) => [g.name, g.rows.map((r) => r.version)])).toEqual([
      ['nginx', ['1.30.8-ck1']],
      ['php', ['8.5.13-ck1']],
    ]);
  });

  it('counts both filters', () => {
    expect(filterCounts(rows)).toEqual({ installed: 2, all: 4 });
  });
});

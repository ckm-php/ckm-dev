import type { CatalogRow } from '../bridge';

export type RuntimeFilter = 'installed' | 'all';

/** One runtime's versions, in catalog order (newest first). */
export interface RuntimeGroup {
  name: string;
  rows: CatalogRow[];
  /** The version in use, if any. */
  selected: string | null;
}

/**
 * Groups the catalog rows by runtime name, keeping the catalog's order of
 * names and versions. `installed` keeps only rows on disk and drops a runtime
 * with none; `all` keeps every row.
 */
export function groupRuntimes(rows: CatalogRow[], filter: RuntimeFilter): RuntimeGroup[] {
  const groups = new Map<string, RuntimeGroup>();
  for (const row of rows) {
    if (filter === 'installed' && !row.installed) {
      continue;
    }
    let group = groups.get(row.name);
    if (!group) {
      group = { name: row.name, rows: [], selected: null };
      groups.set(row.name, group);
    }
    group.rows.push(row);
    if (row.selected) {
      group.selected = row.version;
    }
  }
  return [...groups.values()];
}

/** How many rows each filter shows, for the Tabs counts. */
export function filterCounts(rows: CatalogRow[]): Record<RuntimeFilter, number> {
  return { installed: rows.filter((row) => row.installed).length, all: rows.length };
}

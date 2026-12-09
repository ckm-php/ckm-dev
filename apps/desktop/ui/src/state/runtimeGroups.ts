import type { CatalogRow, CatalogUpdate } from '../bridge';
import { phpSlot } from '../nav';
import { compareVersions } from '../operation';

export type RuntimeFilter = 'installed' | 'all';

/** What a slot's row offers besides Settings: fill the empty slot, or move it to `update`. */
export type SlotAction =
  { kind: 'install'; version: string } | { kind: 'update'; update: CatalogUpdate } | null;

/**
 * One row of the Runtimes store: a slot holds one version (Nginx, MySQL, each PHP line). Its id is
 * the id of the service it runs (`php-8-5`, `nginx`, `mysql`), so the dialog's route, Service tab
 * and log (`service:<slot>`) all use it as is.
 */
export interface RuntimeSlot {
  slot: string;
  name: string;
  /** `PHP 8.5`, `Nginx`, `MySQL`: the row and the dialog. */
  title: string;
  /** `PHP`, `Nginx`, `MySQL`: before a version in messages. */
  product: string;
  description: string;
  /** The version the slot runs; null when nothing is installed in it. */
  current: CatalogRow | null;
  /** The newest version the catalog offers for the slot. */
  newest: CatalogRow;
  /** Other installed versions of the slot (an old PHP patch): uninstall only. */
  leftovers: CatalogRow[];
  action: SlotAction;
}

const DESCRIPTIONS: Record<string, string> = {
  php: 'Runs your sites’ PHP code.',
  nginx: 'The web server in front of every site.',
  mysql: 'The database server for your sites.',
};

const NAME_ORDER = ['php', 'nginx', 'mysql'];

/** The PHP line of a version: `8.5` of `8.5.13-ck1`. */
function phpLine(version: string): string {
  return version.split('.').slice(0, 2).join('.');
}

function slotOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  return row.name === 'php' ? phpSlot(phpLine(row.version)) : row.name;
}

/** The display name of a runtime: `php` is `PHP`. */
export function productOf(name: string): string {
  switch (name) {
    case 'php':
      return 'PHP';
    case 'nginx':
      return 'Nginx';
    case 'mysql':
      return 'MySQL';
    default:
      return name;
  }
}

function titleOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  return row.name === 'php' ? `PHP ${phpLine(row.version)}` : productOf(row.name);
}

function newestOf(rows: CatalogRow[]): CatalogRow {
  return rows.reduce((best, row) => (compareVersions(row.version, best.version) > 0 ? row : best));
}

/**
 * The catalog's rows as one row per slot: PHP lines newest first, then Nginx, then MySQL, then
 * anything else in catalog order. The slot's version is its selected installed row (else its
 * newest installed one); an update comes only from the catalog's own update notice for exactly
 * that version, so the window never offers what `ck update` would refuse.
 */
export function runtimeSlots(
  rows: readonly CatalogRow[],
  updates: readonly CatalogUpdate[],
): RuntimeSlot[] {
  const bySlot = new Map<string, CatalogRow[]>();
  for (const row of rows) {
    const key = slotOf(row);
    bySlot.set(key, [...(bySlot.get(key) ?? []), row]);
  }
  const slots = [...bySlot.entries()].map(([slot, members]): RuntimeSlot => {
    const newest = newestOf(members);
    const installed = members.filter((row) => row.installed);
    const current =
      installed.find((row) => row.selected) ?? (installed.length > 0 ? newestOf(installed) : null);
    const update = current
      ? updates.find((item) => item.name === current.name && item.installed === current.version)
      : undefined;
    const action: SlotAction = current
      ? update
        ? { kind: 'update', update }
        : null
      : { kind: 'install', version: newest.version };
    return {
      slot,
      name: newest.name,
      title: titleOf(newest),
      product: productOf(newest.name),
      description: DESCRIPTIONS[newest.name] ?? '',
      current,
      newest,
      leftovers: installed.filter((row) => row !== current),
      action,
    };
  });
  const rank = (name: string) => {
    const index = NAME_ORDER.indexOf(name);
    return index === -1 ? NAME_ORDER.length : index;
  };
  // A stable sort keeps the catalog order inside a name; PHP lines go newest first.
  return slots.sort(
    (a, b) =>
      rank(a.name) - rank(b.name) ||
      (a.name === 'php' && b.name === 'php'
        ? compareVersions(phpLine(b.newest.version), phpLine(a.newest.version))
        : 0),
  );
}

/** The slots a filter shows: `installed` keeps the slots with a version on disk. */
export function filterSlots(slots: readonly RuntimeSlot[], filter: RuntimeFilter): RuntimeSlot[] {
  return filter === 'installed' ? slots.filter((slot) => slot.current !== null) : [...slots];
}

/** How many slots each filter shows, for the Tabs counts. */
export function filterCounts(slots: readonly RuntimeSlot[]): Record<RuntimeFilter, number> {
  return {
    installed: slots.filter((slot) => slot.current !== null).length,
    all: slots.length,
  };
}

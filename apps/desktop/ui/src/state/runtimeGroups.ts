import type { CatalogRow, CatalogUpdate, SiteInfo } from '../bridge';
import { TOOL_SLOTS, lineOfSlot, phpSlot } from '../nav';
import { compareVersions } from '../operation';

/** What a slot's row offers besides Settings: fill the empty slot, or move it to `update`. */
export type SlotAction =
  { kind: 'install'; version: string } | { kind: 'update'; update: CatalogUpdate } | null;

/**
 * One row of the Runtimes store: a slot holds one version (Nginx, MySQL, Valkey, Mailpit,
 * phpMyAdmin, each PHP line), and Composer's row its newest installed version. A service row's id
 * is the id of the service it runs (`php-8-5`, `nginx`, `mysql`, `valkey`, `mailpit`), so the
 * dialog's route, Service tab and log (`service:<slot>`) all use it as is; a tool row's id is its
 * name (`phpmyadmin`, `composer`).
 */
export interface RuntimeSlot {
  slot: string;
  name: string;
  /** `tool`: no service of its own (phpMyAdmin is Nginx's, Composer is a command), so no state. */
  kind: 'service' | 'tool';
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
  valkey: 'Redis-compatible cache and queue server.',
  mailpit: 'Catches the mail your sites send.',
  phpmyadmin: 'Manage your MySQL databases in the browser.',
  composer: 'PHP’s dependency manager.',
};

const NAME_ORDER = ['php', 'nginx', 'mysql', 'valkey', 'mailpit', 'phpmyadmin', 'composer'];

/** What Composer's About tab offers to copy: run in a project folder, on that project's line. */
export const COMPOSER_EXAMPLE = 'ck composer install';

/** Whether installing or updating `name` stops the services briefly; Composer runs none. */
export function restartsServices(name: string): boolean {
  return name !== 'composer';
}

/** The Redis client an app should use: CK Dev's PHP builds load phpredis by default. */
const REDIS_CLIENT = 'phpredis';

/** The `.env` lines that point an app at a slot's service; empty when the slot has none. */
export function connectionLines(name: string): readonly string[] {
  switch (name) {
    case 'valkey':
      return ['REDIS_HOST=127.0.0.1', 'REDIS_PORT=16379', `REDIS_CLIENT=${REDIS_CLIENT}`];
    case 'mailpit':
      return ['MAIL_MAILER=smtp', 'MAIL_HOST=127.0.0.1', 'MAIL_PORT=11025'];
    // D15 fixes the port; root has no password (D36: the stop helper relies on it).
    case 'mysql':
      return [
        'DB_CONNECTION=mysql',
        'DB_HOST=127.0.0.1',
        'DB_PORT=13306',
        'DB_USERNAME=root',
        'DB_PASSWORD=',
      ];
    default:
      return [];
  }
}

/** The PHP line of a version: `8.5` of `8.5.13-ck1`. */
function phpLine(version: string): string {
  return version.split('.').slice(0, 2).join('.');
}

function slotOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  return row.name === 'php' ? phpSlot(phpLine(row.version)) : row.name;
}

/** The display name of a runtime: `php` is `PHP`, `valkey` is `Redis (Valkey)`. */
export function productOf(name: string): string {
  switch (name) {
    case 'php':
      return 'PHP';
    case 'nginx':
      return 'Nginx';
    case 'mysql':
      return 'MySQL';
    case 'valkey':
      return 'Redis (Valkey)';
    case 'mailpit':
      return 'Mailpit';
    case 'phpmyadmin':
      return 'phpMyAdmin';
    case 'composer':
      return 'Composer';
    default:
      return name;
  }
}

/**
 * A service's name from its id alone (`php-8-5` is `PHP 8.5`, `mysql` is `MySQL`), for rows that
 * have a status but maybe no catalog listing yet.
 */
export function slotTitle(id: string): string {
  const line = lineOfSlot(id);
  return line !== null ? `PHP ${line}` : productOf(id);
}

function titleOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  return row.name === 'php' ? `PHP ${phpLine(row.version)}` : productOf(row.name);
}

function newestOf(rows: CatalogRow[]): CatalogRow {
  return rows.reduce((best, row) => (compareVersions(row.version, best.version) > 0 ? row : best));
}

/**
 * The catalog's rows as one row per slot: PHP lines newest first, then Nginx, MySQL, Valkey,
 * Mailpit, phpMyAdmin and Composer, then anything else in catalog order. The slot's version is its selected installed row
 * (else its newest installed one); an update comes only from the catalog's own update notice for
 * exactly that version, so the window never offers what `ck update` would refuse.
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
      kind: TOOL_SLOTS.includes(slot) ? 'tool' : 'service',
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

/** The sidebar item that holds a runtime: PHP, Database, Mail, or Runtimes for the rest. */
export type NavGroup = 'php' | 'database' | 'mail' | 'runtimes';

export function navGroupOf(name: string): NavGroup {
  switch (name) {
    case 'php':
      return 'php';
    case 'mysql':
    case 'phpmyadmin':
      return 'database';
    case 'mailpit':
      return 'mail';
    default:
      return 'runtimes';
  }
}

/** Each sidebar item's update count, for its badge (none at 0). */
export function updateCounts(
  updates: readonly Pick<CatalogUpdate, 'name'>[],
): Record<NavGroup, number> {
  const counts: Record<NavGroup, number> = { php: 0, database: 0, mail: 0, runtimes: 0 };
  for (const update of updates) counts[navGroupOf(update.name)] += 1;
  return counts;
}

/** The slots one sidebar item holds, in `runtimeSlots` order. */
export function groupSlots(slots: readonly RuntimeSlot[], group: NavGroup): RuntimeSlot[] {
  return slots.filter((slot) => navGroupOf(slot.name) === group);
}

/** The slots with a version on disk, then those the catalog offers to install. */
export function splitInstalled(slots: readonly RuntimeSlot[]): {
  installed: RuntimeSlot[];
  available: RuntimeSlot[];
} {
  return {
    installed: slots.filter((slot) => slot.current !== null),
    available: slots.filter((slot) => slot.current === null),
  };
}

/** One row of the PHP page: a catalog line, its slot and how many sites use it. */
export interface PhpLineRow {
  /** `8.5`. */
  line: string;
  slot: RuntimeSlot;
  /** The sites pinned to this line. */
  sites: number;
}

/** The PHP lines, installed first, each group newest line first, with each line's site count. */
export function phpLines(
  slots: readonly RuntimeSlot[],
  sites: readonly Pick<SiteInfo, 'php_line'>[],
): PhpLineRow[] {
  const rows = groupSlots(slots, 'php').map((slot): PhpLineRow => {
    const line = phpLine(slot.newest.version);
    return { line, slot, sites: sites.filter((site) => site.php_line === line).length };
  });
  return rows.sort(
    (a, b) =>
      Number(b.slot.current !== null) - Number(a.slot.current !== null) ||
      compareVersions(b.line, a.line),
  );
}

/**
 * The line the PHP page shows: the requested one when it is installed, else the newest installed
 * line; null when no line is installed.
 */
export function chosenPhpLine(
  rows: readonly PhpLineRow[],
  requested: string | null,
): string | null {
  const installed = rows.filter((row) => row.slot.current !== null);
  const wanted = installed.find((row) => row.line === requested);
  if (wanted) return wanted.line;
  const newest = installed.reduce<PhpLineRow | null>(
    (best, row) => (best === null || compareVersions(row.line, best.line) > 0 ? row : best),
    null,
  );
  return newest?.line ?? null;
}

import type { CatalogRow, CatalogUpdate, SiteInfo } from '../bridge';
import { TOOL_SLOTS, lineOfSlot, phpSlot } from '../nav';
import { compareVersions } from '../operation';

/** What a slot's row offers besides Settings: fill the empty slot, or move it to `update`. */
export type SlotAction =
  { kind: 'install'; version: string } | { kind: 'update'; update: CatalogUpdate } | null;

/**
 * One row of the Runtimes store: a slot holds one version (Nginx, MySQL, PostgreSQL, Valkey,
 * Mailpit, phpMyAdmin, Adminer, each PHP line, each Node major), and Composer's row its newest
 * installed version. A service row's id is the id of the service it runs (`php-8-5`, `nginx`,
 * `mysql`, `postgresql`, `valkey`, `mailpit`), so the dialog's route, Service tab and log
 * (`service:<slot>`) all use it as is; a tool row's id is its name (`phpmyadmin`, `adminer`,
 * `composer`), and `node-22` for a Node major.
 */
export interface RuntimeSlot {
  slot: string;
  name: string;
  /**
   * `tool`: no service of its own (phpMyAdmin and Adminer are Nginx's, Composer and Node are
   * commands), so no state.
   */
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
  node: 'Runs your projects’ JavaScript tools.',
  nginx: 'The web server in front of every site.',
  mysql: 'The database server for your sites.',
  postgresql: 'The PostgreSQL database server for your sites.',
  valkey: 'Redis-compatible cache and queue server.',
  mailpit: 'Catches the mail your sites send.',
  phpmyadmin: 'Manage your MySQL databases in the browser.',
  adminer: 'Browse PostgreSQL and Redis in the browser.',
  composer: 'PHP’s dependency manager.',
};

const NAME_ORDER = [
  'php',
  'node',
  'nginx',
  'mysql',
  'postgresql',
  'valkey',
  'mailpit',
  'phpmyadmin',
  'adminer',
  'composer',
];

/** What Composer's About tab offers to copy: run in a project folder, on that project's line. */
export const COMPOSER_EXAMPLE = 'composer install';

/**
 * Whether installing or updating `name` stops the services briefly; Composer and Node run none.
 */
export function restartsServices(name: string): boolean {
  return name !== 'composer' && name !== 'node';
}

/** The Redis client an app should use: CK Dev's PHP builds load phpredis by default. */
const REDIS_CLIENT = 'phpredis';

/**
 * The `.env` lines that point an app at a slot's service; empty when the slot has none.
 * `password`: PostgreSQL asks for one, which CK Dev does not keep, so the line holds a
 * placeholder. MySQL's line stays empty either way; the page says to fill it in.
 */
export function connectionLines(name: string, password = false): readonly string[] {
  switch (name) {
    case 'valkey':
      return ['REDIS_HOST=127.0.0.1', 'REDIS_PORT=16379', `REDIS_CLIENT=${REDIS_CLIENT}`];
    case 'mailpit':
      return ['MAIL_MAILER=smtp', 'MAIL_HOST=127.0.0.1', 'MAIL_PORT=11025'];
    // D15 fixes the port.
    case 'mysql':
      return [
        'DB_CONNECTION=mysql',
        'DB_HOST=127.0.0.1',
        'DB_PORT=13306',
        'DB_USERNAME=root',
        'DB_PASSWORD=',
      ];
    // Laravel's default database name; the server starts with none but `postgres`.
    case 'postgresql':
      return [
        'DB_CONNECTION=pgsql',
        'DB_HOST=127.0.0.1',
        'DB_PORT=15432',
        'DB_DATABASE=laravel',
        'DB_USERNAME=postgres',
        password ? 'DB_PASSWORD=<your password>' : 'DB_PASSWORD=',
      ];
    default:
      return [];
  }
}

/** What Uninstall's confirmation says; a PostgreSQL's data folder stays on disk. */
export function uninstallMessage(name: string): string {
  return name === 'postgresql'
    ? 'Its files are removed from this computer. Your databases are kept. You can install it again later.'
    : 'Its files are removed from this computer. You can install it again later.';
}

/** The PHP line of a version: `8.5` of `8.5.13-ck1`. */
function phpLine(version: string): string {
  return version.split('.').slice(0, 2).join('.');
}

/** The Node major of a version: `22` of `22.24.0-20261230-01`. */
export function nodeMajorOf(version: string): string {
  return version.split('.')[0];
}

function slotOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  if (row.name === 'php') return phpSlot(phpLine(row.version));
  return row.name === 'node' ? `node-${nodeMajorOf(row.version)}` : row.name;
}

/** The display name of a runtime: `php` is `PHP`, `valkey` is `Redis (Valkey)`. */
export function productOf(name: string): string {
  switch (name) {
    case 'php':
      return 'PHP';
    case 'node':
      return 'Node';
    case 'nginx':
      return 'Nginx';
    case 'mysql':
      return 'MySQL';
    case 'postgresql':
      return 'PostgreSQL';
    case 'valkey':
      return 'Redis (Valkey)';
    case 'mailpit':
      return 'Mailpit';
    case 'phpmyadmin':
      return 'phpMyAdmin';
    case 'adminer':
      return 'Adminer';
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
  if (row.name === 'php') return `PHP ${phpLine(row.version)}`;
  return row.name === 'node' ? `Node ${nodeMajorOf(row.version)}` : productOf(row.name);
}

function newestOf(rows: CatalogRow[]): CatalogRow {
  return rows.reduce((best, row) => (compareVersions(row.version, best.version) > 0 ? row : best));
}

/**
 * The catalog's rows as one row per slot: PHP lines and then Node majors, newest first, then
 * Nginx, MySQL, PostgreSQL, Valkey, Mailpit, phpMyAdmin, Adminer and Composer, then anything
 * else in catalog order.
 * The slot's version is its selected installed row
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
      kind: TOOL_SLOTS.includes(slot) || newest.name === 'node' ? 'tool' : 'service',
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
  // A stable sort keeps the catalog order inside a name; PHP lines and Node majors go newest
  // first.
  return slots.sort(
    (a, b) =>
      rank(a.name) - rank(b.name) ||
      (a.name === b.name && (a.name === 'php' || a.name === 'node')
        ? compareVersions(b.newest.version, a.newest.version)
        : 0),
  );
}

/** Whether `id` is a site's start-up command: its service belongs to the site, not to a list. */
export function isSiteService(id: string): boolean {
  return id.startsWith('site-');
}

/** The services of the runtimes, without the sites' start-up commands. */
export function runtimeServices<T extends { id: string }>(services: readonly T[]): T[] {
  return services.filter((service) => !isSiteService(service.id));
}

/** The sidebar item that holds a runtime: PHP, Node, Database, Mail, or Runtimes for the rest. */
export type NavGroup = 'php' | 'node' | 'database' | 'mail' | 'runtimes';

export function navGroupOf(name: string): NavGroup {
  switch (name) {
    case 'php':
      return 'php';
    case 'node':
      return 'node';
    case 'mysql':
    case 'postgresql':
    case 'valkey':
    case 'phpmyadmin':
    case 'adminer':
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
  const counts: Record<NavGroup, number> = {
    php: 0,
    node: 0,
    database: 0,
    mail: 0,
    runtimes: 0,
  };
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

/** The PHP lines, newest first whether installed or not, with each line's site count. */
export function phpLines(
  slots: readonly RuntimeSlot[],
  sites: readonly Pick<SiteInfo, 'php_line'>[],
): PhpLineRow[] {
  return groupSlots(slots, 'php').map((slot): PhpLineRow => {
    const line = phpLine(slot.newest.version);
    return { line, slot, sites: sites.filter((site) => site.php_line === line).length };
  });
}

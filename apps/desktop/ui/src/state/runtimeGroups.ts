import type { CatalogRow, CatalogUpdate, SiteInfo } from '../bridge';
import { lineOfSlot, phpSlot } from '../nav';

/** Fill an empty slot or move to `update`. */
export type SlotAction =
  { kind: 'install'; version: string } | { kind: 'update'; update: CatalogUpdate } | null;

/** One row of the Runtimes store; a service slot's id is its service id, a tool's is its name. */
export interface RuntimeSlot {
  slot: string;
  name: string;
  /** `tool` has no service, so no state. */
  kind: 'service' | 'tool';
  title: string;
  /** Used before a version in messages. */
  product: string;
  description: string;
  /** Null when nothing is installed. */
  current: CatalogRow | null;
  newest: CatalogRow;
  /** Other installed versions: uninstall only. */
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

/** PHP builds load phpredis by default. */
const REDIS_CLIENT = 'phpredis';

/** `.env` lines; no database password is kept, so `DB_PASSWORD` stays empty. */
export function connectionLines(name: string): readonly string[] {
  switch (name) {
    case 'valkey':
      return ['REDIS_HOST=127.0.0.1', 'REDIS_PORT=16379', `REDIS_CLIENT=${REDIS_CLIENT}`];
    case 'mailpit':
      return ['MAIL_MAILER=smtp', 'MAIL_HOST=127.0.0.1', 'MAIL_PORT=11025'];
    // D15.
    case 'mysql':
      return [
        'DB_CONNECTION=mysql',
        'DB_HOST=127.0.0.1',
        'DB_PORT=13306',
        'DB_USERNAME=root',
        'DB_PASSWORD=',
      ];
    // Laravel's default name; only `postgres` exists at first.
    case 'postgresql':
      return [
        'DB_CONNECTION=pgsql',
        'DB_HOST=127.0.0.1',
        'DB_PORT=15432',
        'DB_DATABASE=laravel',
        'DB_USERNAME=postgres',
        'DB_PASSWORD=',
      ];
    default:
      return [];
  }
}

/** A PostgreSQL data folder stays on disk. */
export function uninstallMessage(name: string): string {
  return name === 'postgresql'
    ? 'Its files are removed from this computer. Your databases are kept. You can install it again later.'
    : 'Its files are removed from this computer. You can install it again later.';
}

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

function productOf(name: string): string {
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

/** For rows with a status but no catalog listing. */
export function slotTitle(id: string): string {
  const line = lineOfSlot(id);
  return line !== null ? `PHP ${line}` : productOf(id);
}

function titleOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  if (row.name === 'php') return `PHP ${phpLine(row.version)}`;
  return row.name === 'node' ? `Node ${nodeMajorOf(row.version)}` : productOf(row.name);
}

/**
 * One row per slot from rows sorted newest first per name. An update comes only from the
 * catalog's notice for the slot's version, so nothing `ck update` would refuse is offered.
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
    // The first row stands in if none is marked.
    const newest = members.find((row) => row.newest) ?? members[0];
    const installed = members.filter((row) => row.installed);
    const current = installed.find((row) => row.selected) ?? installed[0] ?? null;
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
      kind: newest.own_service ? 'service' : 'tool',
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
  // Stable sort keeps newest first within a name.
  return slots.sort((a, b) => rank(a.name) - rank(b.name));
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

/** None at 0. */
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
  line: string;
  slot: RuntimeSlot;
  sites: number;
}

/** Newest first, installed or not. */
export function phpLines(
  slots: readonly RuntimeSlot[],
  sites: readonly Pick<SiteInfo, 'php_line'>[],
): PhpLineRow[] {
  return groupSlots(slots, 'php').map((slot): PhpLineRow => {
    const line = phpLine(slot.newest.version);
    return { line, slot, sites: sites.filter((site) => site.php_line === line).length };
  });
}

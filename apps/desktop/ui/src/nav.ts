import { useEffect, useState } from 'react';

/** The app's pages. Each one is a hash route: `#/<page>`. */
export type Page =
  'dashboard' | 'sites' | 'php' | 'node' | 'database' | 'mail' | 'runtimes' | 'settings' | 'about';

export const PAGES: readonly Page[] = [
  'dashboard',
  'sites',
  'php',
  'node',
  'database',
  'mail',
  'runtimes',
  'settings',
  'about',
];

/**
 * Pages that were folded into others: each service's controls and log are on its page, the engine
 * log in Settings. An old link lands on the page that holds them now.
 */
const MOVED: Readonly<Record<string, Page>> = { services: 'runtimes', logs: 'settings' };

export const DEFAULT_PAGE: Page = 'dashboard';

export function pageHref(page: Page): string {
  return `#/${page}`;
}

/** The site details tabs, in the order they show; the first is the default. */
export const SITE_TABS = ['overview', 'rewrite', 'startup', 'logs'] as const;
export type SiteTab = (typeof SITE_TABS)[number];

/** Every tab a runtime's view can show, wherever it sits. */
export const RUNTIME_TABS = [
  'service',
  'settings',
  'password',
  'fpm',
  'extensions',
  'config',
  'logs',
  'about',
] as const;
export type RuntimeTab = (typeof RUNTIME_TABS)[number];

/** The chosen PHP line's tabs on the PHP page; Start and Stop sit in the line's header. */
export const PHP_TABS = [
  'settings',
  'extensions',
  'fpm',
  'config',
  'logs',
  'about',
] as const satisfies readonly RuntimeTab[];
export type PhpTab = (typeof PHP_TABS)[number];

/** The database servers, each with its own page under the Database list. */
const DATABASE_SLOTS = ['mysql', 'postgresql', 'valkey'] as const;
export type DatabaseSlot = (typeof DATABASE_SLOTS)[number];

export type DatabaseTab = Extract<
  RuntimeTab,
  'settings' | 'password' | 'config' | 'logs' | 'about'
>;

/**
 * Each database page's tabs; Start and Stop sit in its card. PostgreSQL's Settings is its
 * password, MySQL's password has its own tab, and Redis (Valkey) has no settings form.
 */
export const DATABASE_TABS: Readonly<Record<DatabaseSlot, readonly DatabaseTab[]>> = {
  mysql: ['settings', 'password', 'config', 'logs', 'about'],
  postgresql: ['settings', 'config', 'logs', 'about'],
  valkey: ['config', 'logs', 'about'],
};

/** The Runtimes dialog slots with a settings form. */
const SETTINGS_SLOTS: readonly string[] = ['nginx'];

/** The Runtimes dialog slots with a generated config the viewer shows. */
const CONFIG_SLOTS: readonly string[] = ['nginx'];

/**
 * The rows that run no service of their own: Composer is a command, and phpMyAdmin and Adminer
 * are served by Nginx, so a Service or Logs tab there would act on Nginx for every site.
 */
export const TOOL_SLOTS: readonly string[] = ['phpmyadmin', 'adminer', 'composer'];

/**
 * The tabs the Runtimes dialog of `slot` shows, in order: Nginx has Settings and Config, every
 * other service Service, Logs and About, and a tool row (`TOOL_SLOTS`) About only. PHP, Node,
 * the databases and their tools, and Mailpit have their own pages (`slotHref`), never the dialog.
 */
export function runtimeTabs(slot: string): readonly RuntimeTab[] {
  if (TOOL_SLOTS.includes(slot)) return ['about'];
  return RUNTIME_TABS.filter((tab) => {
    if (tab === 'password' || tab === 'fpm' || tab === 'extensions') return false;
    if (tab === 'settings') return SETTINGS_SLOTS.includes(slot);
    if (tab === 'config') return CONFIG_SLOTS.includes(slot);
    return true;
  });
}

/** The tab the dialog of `slot` opens on: Settings when it has one, else its first tab. */
export function defaultRuntimeTab(slot: string): RuntimeTab {
  const tabs = runtimeTabs(slot);
  return tabs.includes('settings') ? 'settings' : tabs[0];
}

/**
 * Where the window is: a page, an optional site (`#/sites/<slug>?tab=<tab>`), the add request,
 * the runtime dialog (`#/runtimes/<slot>?tab=<tab>`), the PHP line (`#/php/<line>?tab=<tab>`) and
 * the database (`#/database/<slot>?tab=<tab>`). Every field is a primitive, so two routes compare
 * field by field.
 */
export interface Route {
  page: Page;
  /** The site of `#/sites/<slug>`; null on every other route. */
  site: string | null;
  /** The site's tab; null without a site, or when the hash names no known tab. */
  siteTab: SiteTab | null;
  /** `#/sites?add`: open the Add site form. */
  add: boolean;
  /** The slot whose dialog is open (`#/runtimes/<slot>`); null on every other route. */
  runtime: string | null;
  /** The dialog's tab; null without a slot, or when the hash names no known tab. */
  runtimeTab: RuntimeTab | null;
  /**
   * The line of `#/php/<line>` (`8.5`); null on `#/php` and on other pages. The page shows the
   * list of lines when this is null or not installed.
   */
  phpLine: string | null;
  /** The PHP page's tab; null off that page, or when the hash names no known tab. */
  phpTab: PhpTab | null;
  /** The database of `#/database/<slot>`; null on the list and on other pages. */
  database: DatabaseSlot | null;
  /** The database page's tab; null without a database, or when the hash names no known tab. */
  databaseTab: DatabaseTab | null;
}

/** A site's details, on its first tab or on `tab`. */
export function siteHref(slug: string, tab?: SiteTab): string {
  const base = `#/sites/${encodeURIComponent(slug)}`;
  return tab ? `${base}?tab=${tab}` : base;
}

/**
 * A runtime slot is the id of the one service it runs: `php-8-5` for a PHP line, `nginx`,
 * `mysql`, `postgresql`, `valkey`, `mailpit`. Service controls and logs use it as is
 * (`service:<slot>` is its log). A tool row's slot is its runtime name (`phpmyadmin`, `adminer`,
 * `composer`), and `node-22` for a Node major.
 */
export function phpSlot(line: string): string {
  return `php-${line.replace('.', '-')}`;
}

/** The PHP line of a slot (`8.5` of `php-8-5`); null for any other slot. */
export function lineOfSlot(slot: string): string | null {
  const match = /^php-(\d+)-(\d+)$/.exec(slot);
  return match ? `${match[1]}.${match[2]}` : null;
}

/** The runtime dialog of `slot`, on its first tab or on `tab`. */
export function runtimeHref(slot: string, tab?: RuntimeTab): string {
  const base = `#/runtimes/${encodeURIComponent(slot)}`;
  return tab ? `${base}?tab=${tab}` : base;
}

/** The PHP page: the list of lines, or `line` on its first tab or on `tab`. */
export function phpHref(line?: string | null, tab?: PhpTab): string {
  const base = line ? `#/php/${encodeURIComponent(line)}` : pageHref('php');
  return tab ? `${base}?tab=${tab}` : base;
}

/** A database's page, on its first tab or on `tab`. */
export function databaseHref(slot: DatabaseSlot, tab?: DatabaseTab): string {
  const base = `${pageHref('database')}/${slot}`;
  return tab ? `${base}?tab=${tab}` : base;
}

export const ADD_SITE_HREF = '#/sites?add';

function decoded(segment: string | undefined): string | null {
  if (!segment) return null;
  try {
    return decodeURIComponent(segment);
  } catch {
    return null;
  }
}

function knownTab<T extends string>(
  tabs: readonly T[],
  value: string | null | undefined,
): T | null {
  return tabs.find((tab) => tab === value) ?? null;
}

/**
 * Where a runtime slot's controls live, on `tab` when that page has it: a PHP line on the PHP page,
 * a Node major on the Node page, MySQL, PostgreSQL and Redis (Valkey) on their database pages,
 * phpMyAdmin and Adminer on the Database list, Mailpit on the Mail page, and every other slot in
 * its Runtimes dialog. Every link to a runtime goes through here.
 */
export function slotHref(slot: string, tab?: RuntimeTab | null): string {
  const line = lineOfSlot(slot);
  if (line !== null) return phpHref(line, knownTab(PHP_TABS, tab) ?? undefined);
  if (/^node-\d+$/.test(slot)) return pageHref('node');
  switch (slot) {
    case 'mysql':
    case 'postgresql':
    case 'valkey':
      return databaseHref(slot, knownTab(DATABASE_TABS[slot], tab) ?? undefined);
    // A tool is a row of the Database list, with no page or tabs of its own.
    case 'phpmyadmin':
    case 'adminer':
      return pageHref('database');
    case 'mailpit':
      return pageHref('mail');
    default:
      return runtimeHref(slot, knownTab(runtimeTabs(slot), tab) ?? undefined);
  }
}

/**
 * The hash an old link now goes to, null when it still works: `#/logs?source=x` → `#/settings`,
 * `#/runtimes/php-8-5?tab=fpm` → `#/php/8.5?tab=fpm`, `#/runtimes/mailpit` → `#/mail`,
 * `#/database?tab=config` (once MySQL's tab) → `#/database/mysql?tab=config`. The result never
 * moves again, so the replace in `useRoute` cannot loop.
 */
export function movedHash(hash: string): string | null {
  const [path, query = ''] = hash.replace(/^#\/?/, '').split('?');
  const [name, rest] = path.split('/');
  if (Object.hasOwn(MOVED, name)) return pageHref(MOVED[name]);
  const wanted = new URLSearchParams(query).get('tab');
  const tab = knownTab(RUNTIME_TABS, wanted);
  if (name === 'database' && !rest && wanted !== null) return slotHref('mysql', tab);
  if (name !== 'runtimes') return null;
  const slot = decoded(rest);
  if (slot === null) return null;
  const target = slotHref(slot, tab);
  return target.startsWith('#/runtimes/') ? null : target;
}

/**
 * Reads a hash such as `#/sites`, `#/sites/myapp?tab=logs`, `#/php/8.5?tab=fpm` or
 * `#/database/mysql?tab=logs`; an unknown page is the dashboard, and an unknown tab, line or
 * database is null (the page's default).
 */
export function routeFromHash(hash: string): Route {
  const [path, query = ''] = hash.replace(/^#\/?/, '').split('?');
  const [name, rest] = path.split('/');
  const page = (PAGES as readonly string[]).includes(name) ? (name as Page) : DEFAULT_PAGE;
  const tab = new URLSearchParams(query).get('tab');
  const site = page === 'sites' ? decoded(rest) : null;
  const runtime = page === 'runtimes' ? decoded(rest) : null;
  const line = page === 'php' ? decoded(rest) : null;
  const database = page === 'database' ? knownTab(DATABASE_SLOTS, rest) : null;
  return {
    page,
    site,
    siteTab: site !== null ? knownTab(SITE_TABS, tab) : null,
    add: page === 'sites' && site === null && query.split('&').includes('add'),
    runtime,
    runtimeTab: runtime !== null ? knownTab(runtimeTabs(runtime), tab) : null,
    phpLine: line !== null && /^\d+\.\d+$/.test(line) ? line : null,
    phpTab: page === 'php' ? knownTab(PHP_TABS, tab) : null,
    database,
    databaseTab: database !== null ? knownTab(DATABASE_TABS[database], tab) : null,
  };
}

function sameRoute(a: Route, b: Route): boolean {
  return (Object.keys(a) as (keyof Route)[]).every((key) => a[key] === b[key]);
}

/** The current route, kept in step with the location hash; an old link is replaced. */
export function useRoute(): Route {
  const [route, setRoute] = useState<Route>(() =>
    routeFromHash(movedHash(window.location.hash) ?? window.location.hash),
  );
  useEffect(() => {
    const onChange = () => {
      const moved = movedHash(window.location.hash);
      // Replaced, not pushed, so Back does not return to the old link; the replace fires
      // hashchange again with the new hash.
      if (moved !== null) {
        window.location.replace(moved);
        return;
      }
      setRoute((current) => {
        const next = routeFromHash(window.location.hash);
        return sameRoute(next, current) ? current : next;
      });
    };
    window.addEventListener('hashchange', onChange);
    onChange();
    return () => window.removeEventListener('hashchange', onChange);
  }, []);
  return route;
}

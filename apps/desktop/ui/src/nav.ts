import { useEffect, useState } from 'react';

/** Each page is a hash route `#/<page>`. */
export type Page =
  'dashboard' | 'sites' | 'php' | 'node' | 'database' | 'mail' | 'runtimes' | 'settings' | 'about';

const PAGES: readonly Page[] = [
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

/** Old pages folded into others, so old links still land. */
const MOVED: Readonly<Record<string, Page>> = { services: 'runtimes', logs: 'settings' };

const DEFAULT_PAGE: Page = 'dashboard';

export function pageHref(page: Page): string {
  return `#/${page}`;
}

/** The first is the default. */
const SITE_TABS = ['overview', 'rewrite', 'startup', 'logs'] as const;
export type SiteTab = (typeof SITE_TABS)[number];

const RUNTIME_TABS = [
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

const DATABASE_SLOTS = ['mysql', 'postgresql', 'valkey'] as const;
export type DatabaseSlot = (typeof DATABASE_SLOTS)[number];

export type DatabaseTab = Extract<
  RuntimeTab,
  'settings' | 'password' | 'config' | 'logs' | 'about'
>;

/** Redis (Valkey) has no settings form. */
export const DATABASE_TABS: Readonly<Record<DatabaseSlot, readonly DatabaseTab[]>> = {
  mysql: ['settings', 'password', 'config', 'logs', 'about'],
  postgresql: ['settings', 'config', 'logs', 'about'],
  valkey: ['config', 'logs', 'about'],
};

const SETTINGS_SLOTS: readonly string[] = ['nginx'];

const CONFIG_SLOTS: readonly string[] = ['nginx'];

/** No service of their own, so a Service tab would act on Nginx for every site. */
const TOOL_SLOTS: readonly string[] = ['phpmyadmin', 'adminer', 'composer'];

/** Tool rows show About only; PHP, Node, databases and Mailpit have their own pages. */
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

/** Every field is a primitive, so routes compare field by field. */
export interface Route {
  page: Page;
  site: string | null;
  /** Null for an unknown tab. */
  siteTab: SiteTab | null;
  add: boolean;
  runtime: string | null;
  /** Null for an unknown tab. */
  runtimeTab: RuntimeTab | null;
  /** Null or not installed shows the list of lines. */
  phpLine: string | null;
  /** Null for an unknown tab. */
  phpTab: PhpTab | null;
  database: DatabaseSlot | null;
  /** Null for an unknown tab. */
  databaseTab: DatabaseTab | null;
}

/** A site's details, on its first tab or on `tab`. */
export function siteHref(slug: string, tab?: SiteTab): string {
  const base = `#/sites/${encodeURIComponent(slug)}`;
  return tab ? `${base}?tab=${tab}` : base;
}

/** A slot is its service id (`php-8-5`, `nginx`); tool rows use the runtime name, Node `node-22`. */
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

/** Where a slot's controls live. Every link to a runtime goes through here. */
export function slotHref(slot: string, tab?: RuntimeTab | null): string {
  const line = lineOfSlot(slot);
  if (line !== null) return phpHref(line, knownTab(PHP_TABS, tab) ?? undefined);
  if (/^node-\d+$/.test(slot)) return pageHref('node');
  switch (slot) {
    case 'mysql':
    case 'postgresql':
    case 'valkey':
      return databaseHref(slot, knownTab(DATABASE_TABS[slot], tab) ?? undefined);
    case 'phpmyadmin':
    case 'adminer':
      return pageHref('database');
    case 'mailpit':
      return pageHref('mail');
    default:
      return runtimeHref(slot, knownTab(runtimeTabs(slot), tab) ?? undefined);
  }
}

/** Where an old link goes, or null. The result never moves again, so `useRoute` cannot loop. */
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

/** Unknown pages show the dashboard. */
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
      // Replaced so Back skips the old link.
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

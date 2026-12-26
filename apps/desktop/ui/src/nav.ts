import { useEffect, useState } from 'react';

/** The app's pages. Each one is a hash route: `#/<page>`. */
export type Page = 'dashboard' | 'sites' | 'runtimes' | 'settings';

export const PAGES: readonly Page[] = ['dashboard', 'sites', 'runtimes', 'settings'];

/**
 * Pages that were folded into others: each service's controls and log are in its runtime
 * dialog, the engine log in Settings. An old link lands on the page that holds them now.
 */
const MOVED: Readonly<Record<string, Page>> = { services: 'runtimes', logs: 'settings' };

/** The hash an old page's link now goes to (`#/logs?source=x` → `#/settings`); null otherwise. */
export function movedHash(hash: string): string | null {
  const name = hash.replace(/^#\/?/, '').split(/[/?]/)[0];
  const page = Object.hasOwn(MOVED, name) ? MOVED[name] : undefined;
  return page ? pageHref(page) : null;
}

export const DEFAULT_PAGE: Page = 'dashboard';

export function pageHref(page: Page): string {
  return `#/${page}`;
}

/** The site details tabs, in the order they show; the first is the default. */
export const SITE_TABS = ['overview', 'directories', 'ssl', 'logs'] as const;
export type SiteTab = (typeof SITE_TABS)[number];

/** Every runtime dialog tab, in the order they show; the first is the default. */
export const RUNTIME_TABS = [
  'service',
  'settings',
  'fpm',
  'extensions',
  'config',
  'logs',
  'about',
] as const;
export type RuntimeTab = (typeof RUNTIME_TABS)[number];

/** The tabs PHP-FPM alone has. */
const PHP_ONLY_TABS: readonly RuntimeTab[] = ['fpm', 'extensions'];

/** The other slots with a settings form; the rest have none. */
const SETTINGS_SLOTS: readonly string[] = ['nginx', 'mysql'];

/** The other slots with a generated config the viewer shows (Mailpit takes arguments only). */
const CONFIG_SLOTS: readonly string[] = ['nginx', 'mysql', 'valkey'];

/**
 * The rows that run no service of their own: Composer is a command, and phpMyAdmin is served by
 * Nginx, so a Service or Logs tab there would act on Nginx for every site. Their dialog is About
 * only.
 */
export const TOOL_SLOTS: readonly string[] = ['phpmyadmin', 'composer'];

/**
 * The tabs the dialog of `slot` shows, in order: a PHP line (`php-8-5`) has all of them; Nginx and
 * MySQL have Settings and Config; Valkey has Config; every other service has Service, Logs and
 * About; a tool row (`TOOL_SLOTS`) has About only.
 */
export function runtimeTabs(slot: string): readonly RuntimeTab[] {
  if (slot.startsWith('php-')) return RUNTIME_TABS;
  if (TOOL_SLOTS.includes(slot)) return ['about'];
  return RUNTIME_TABS.filter((tab) => {
    if (PHP_ONLY_TABS.includes(tab)) return false;
    if (tab === 'settings') return SETTINGS_SLOTS.includes(slot);
    if (tab === 'config') return CONFIG_SLOTS.includes(slot);
    return true;
  });
}

/**
 * Where the window is: a page, an optional site (`#/sites/<slug>?tab=<tab>`), the add request
 * and the runtime dialog (`#/runtimes/<slot>?tab=<tab>`).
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
}

/** A site's details, on its first tab or on `tab`. */
export function siteHref(slug: string, tab?: SiteTab): string {
  const base = `#/sites/${encodeURIComponent(slug)}`;
  return tab ? `${base}?tab=${tab}` : base;
}

/**
 * A runtime slot is the id of the one service it runs: `php-8-5` for a PHP line, `nginx`,
 * `mysql`, `valkey`, `mailpit`. The dialog's Service and Logs tabs use it as is
 * (`service:<slot>` is its log). A tool row's slot is its runtime name (`phpmyadmin`, `composer`).
 */
export function phpSlot(line: string): string {
  return `php-${line.replace('.', '-')}`;
}

/** The runtime dialog of `slot`, on its first tab or on `tab`. */
export function runtimeHref(slot: string, tab?: RuntimeTab): string {
  const base = `#/runtimes/${encodeURIComponent(slot)}`;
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

function knownTab<T extends string>(tabs: readonly T[], value: string | null): T | null {
  return tabs.find((tab) => tab === value) ?? null;
}

/**
 * Reads a hash such as `#/sites`, `#/sites/myapp?tab=ssl` or `#/runtimes/nginx?tab=logs`; an
 * unknown page is the dashboard, and an unknown tab is null (the first tab).
 */
export function routeFromHash(hash: string): Route {
  const [path, query = ''] = hash.replace(/^#\/?/, '').split('?');
  const [name, rest] = path.split('/');
  const page = (PAGES as readonly string[]).includes(name) ? (name as Page) : DEFAULT_PAGE;
  const params = new URLSearchParams(query);
  const site = page === 'sites' ? decoded(rest) : null;
  const runtime = page === 'runtimes' ? decoded(rest) : null;
  return {
    page,
    site,
    siteTab: site !== null ? knownTab(SITE_TABS, params.get('tab')) : null,
    add: page === 'sites' && site === null && query.split('&').includes('add'),
    runtime,
    runtimeTab: runtime !== null ? knownTab(runtimeTabs(runtime), params.get('tab')) : null,
  };
}

function sameRoute(a: Route, b: Route): boolean {
  return (Object.keys(a) as (keyof Route)[]).every((key) => a[key] === b[key]);
}

/** The current route, kept in step with the location hash; an old page's link is replaced. */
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

import { useEffect, useState } from 'react';

/** The app's pages. Each one is a hash route: `#/<page>`. */
export type Page = 'dashboard' | 'sites' | 'services' | 'runtimes' | 'logs' | 'settings';

export const PAGES: readonly Page[] = [
  'dashboard',
  'sites',
  'services',
  'runtimes',
  'logs',
  'settings',
];

export const DEFAULT_PAGE: Page = 'dashboard';

export function pageHref(page: Page): string {
  return `#/${page}`;
}

/**
 * Where the window is: a page, an optional site (`#/sites/<slug>`), the add request and the
 * log to open (`#/logs?source=<id>`).
 */
export interface Route {
  page: Page;
  /** The site of `#/sites/<slug>`; null on every other route. */
  site: string | null;
  /** `#/sites?add`: open the Add site form. */
  add: boolean;
  /** The log id of `#/logs?source=<id>`; null on every other route. */
  log: string | null;
}

export function siteHref(slug: string): string {
  return `#/sites/${encodeURIComponent(slug)}`;
}

export const ADD_SITE_HREF = '#/sites?add';

/** The Logs page opened on one log (an id from the bridge's `logSources`). */
export function logHref(id: string): string {
  return `#/logs?source=${encodeURIComponent(id)}`;
}

/** Reads a hash such as `#/sites` or `#/sites/myapp`; an unknown page is the dashboard. */
export function routeFromHash(hash: string): Route {
  const [path, query = ''] = hash.replace(/^#\/?/, '').split('?');
  const [name, rest] = path.split('/');
  const page = (PAGES as readonly string[]).includes(name) ? (name as Page) : DEFAULT_PAGE;
  let site: string | null = null;
  if (page === 'sites' && rest) {
    try {
      site = decodeURIComponent(rest);
    } catch {
      site = null;
    }
  }
  const add = page === 'sites' && site === null && query.split('&').includes('add');
  const log = page === 'logs' ? new URLSearchParams(query).get('source') : null;
  return { page, site, add, log };
}

/** The current route, kept in step with the location hash. */
export function useRoute(): Route {
  const [route, setRoute] = useState<Route>(() => routeFromHash(window.location.hash));
  useEffect(() => {
    const onChange = () =>
      setRoute((current) => {
        const next = routeFromHash(window.location.hash);
        return next.page === current.page &&
          next.site === current.site &&
          next.add === current.add &&
          next.log === current.log
          ? current
          : next;
      });
    window.addEventListener('hashchange', onChange);
    onChange();
    return () => window.removeEventListener('hashchange', onChange);
  }, []);
  return route;
}

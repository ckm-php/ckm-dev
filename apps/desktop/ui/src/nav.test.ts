import { describe, expect, test } from 'vitest';
import { movedHash, phpSlot, routeFromHash, runtimeHref, runtimeTabs, siteHref } from './nav';

describe('routeFromHash', () => {
  test('a runtime dialog route names its slot and tab', () => {
    expect(routeFromHash(runtimeHref(phpSlot('8.5'), 'logs'))).toMatchObject({
      page: 'runtimes',
      runtime: 'php-8-5',
      runtimeTab: 'logs',
      site: null,
      siteTab: null,
    });
    expect(routeFromHash('#/runtimes/nginx')).toMatchObject({ runtime: 'nginx', runtimeTab: null });
    expect(routeFromHash('#/runtimes')).toMatchObject({ runtime: null, runtimeTab: null });
    // A tab the dialog does not have opens its first tab.
    expect(routeFromHash('#/runtimes/nginx?tab=ssl').runtimeTab).toBeNull();
  });

  test('only a PHP line has the FPM and Extensions tabs', () => {
    expect(runtimeTabs('php-8-5')).toEqual([
      'service',
      'settings',
      'fpm',
      'extensions',
      'config',
      'logs',
      'about',
    ]);
    expect(runtimeTabs('nginx')).toEqual(['service', 'settings', 'config', 'logs', 'about']);
    expect(routeFromHash(runtimeHref('php-8-5', 'fpm')).runtimeTab).toBe('fpm');
    expect(routeFromHash(runtimeHref('mysql', 'config')).runtimeTab).toBe('config');
    // Nginx has no FPM tab, so the link opens its first tab.
    expect(routeFromHash('#/runtimes/nginx?tab=fpm').runtimeTab).toBeNull();
    expect(routeFromHash('#/runtimes/mysql?tab=extensions').runtimeTab).toBeNull();
  });

  test('a site tab route names its site and tab', () => {
    expect(routeFromHash(siteHref('my-app', 'directories'))).toMatchObject({
      page: 'sites',
      site: 'my-app',
      siteTab: 'directories',
      add: false,
      runtime: null,
    });
    expect(routeFromHash('#/sites/myapp')).toMatchObject({ site: 'myapp', siteTab: null });
    expect(routeFromHash('#/sites/myapp?tab=about').siteTab).toBeNull();
    expect(routeFromHash('#/sites?add')).toMatchObject({ site: null, siteTab: null, add: true });
  });

  test('the folded Services and Logs pages send their old links on', () => {
    expect(movedHash('#/services')).toBe('#/runtimes');
    expect(movedHash('#/logs?source=service%3Anginx')).toBe('#/settings');
    expect(movedHash('#/runtimes/nginx')).toBeNull();
    expect(movedHash('#/constructor')).toBeNull();
  });
});

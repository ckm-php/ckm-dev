import { describe, expect, test } from 'vitest';
import {
  databaseHref,
  defaultRuntimeTab,
  movedHash,
  phpHref,
  phpSlot,
  routeFromHash,
  runtimeHref,
  runtimeTabs,
  siteHref,
  slotHref,
} from './nav';

describe('routeFromHash', () => {
  test('a runtime dialog route names its slot and tab', () => {
    expect(routeFromHash(runtimeHref('nginx', 'logs'))).toMatchObject({
      page: 'runtimes',
      runtime: 'nginx',
      runtimeTab: 'logs',
      site: null,
      siteTab: null,
      phpLine: null,
    });
    expect(routeFromHash('#/runtimes/nginx')).toMatchObject({ runtime: 'nginx', runtimeTab: null });
    expect(routeFromHash('#/runtimes')).toMatchObject({ runtime: null, runtimeTab: null });
    // A tab the dialog does not have opens its default tab.
    expect(routeFromHash('#/runtimes/nginx?tab=ssl').runtimeTab).toBeNull();
    expect(routeFromHash('#/runtimes/nginx?tab=fpm').runtimeTab).toBeNull();
  });

  test('the dialog tabs fit each remaining slot, and it opens on Settings when it has one', () => {
    expect(runtimeTabs('nginx')).toEqual(['service', 'settings', 'config', 'logs', 'about']);
    expect(runtimeTabs('composer')).toEqual(['about']);
    // A runtime added later gets the plain service tabs.
    expect(runtimeTabs('later')).toEqual(['service', 'logs', 'about']);
    expect(defaultRuntimeTab('nginx')).toBe('settings');
    expect(defaultRuntimeTab('composer')).toBe('about');
  });

  test('a PHP route names its line and tab; no line or an odd one leaves the choice to the page', () => {
    expect(routeFromHash(phpHref('8.5', 'fpm'))).toMatchObject({
      page: 'php',
      phpLine: '8.5',
      phpTab: 'fpm',
      runtime: null,
      database: null,
      databaseTab: null,
    });
    expect(routeFromHash('#/php')).toMatchObject({ page: 'php', phpLine: null, phpTab: null });
    expect(routeFromHash('#/php?tab=extensions')).toMatchObject({
      phpLine: null,
      phpTab: 'extensions',
    });
    expect(routeFromHash('#/php/latest').phpLine).toBeNull();
    // The PHP page has no Service tab: Start and Stop are in the line's header.
    expect(routeFromHash('#/php/8.5?tab=service').phpTab).toBeNull();
  });

  test('the Database list, each database, Mail and About are routes of their own', () => {
    expect(routeFromHash('#/database')).toMatchObject({
      page: 'database',
      database: null,
      databaseTab: null,
    });
    expect(routeFromHash(databaseHref('postgresql', 'settings'))).toMatchObject({
      page: 'database',
      database: 'postgresql',
      databaseTab: 'settings',
      phpTab: null,
    });
    expect(routeFromHash('#/database/valkey?tab=settings')).toMatchObject({
      database: 'valkey',
      databaseTab: null,
    });
    expect(routeFromHash('#/database/mysql?tab=password').databaseTab).toBe('password');
    expect(routeFromHash('#/database/postgresql?tab=password').databaseTab).toBeNull();
    expect(routeFromHash('#/database/sqlite').database).toBeNull();
    expect(routeFromHash('#/mail').page).toBe('mail');
    expect(routeFromHash('#/about').page).toBe('about');
    expect(routeFromHash('#/nowhere').page).toBe('dashboard');
  });

  test('a site has Overview, URL rewrite, Start-up and Logs; an old SSL link opens Overview', () => {
    expect(routeFromHash('#/sites/myapp?tab=startup').siteTab).toBe('startup');
    expect(routeFromHash('#/sites/myapp?tab=rewrite').siteTab).toBe('rewrite');
    expect(routeFromHash(siteHref('my-app', 'logs'))).toMatchObject({
      page: 'sites',
      site: 'my-app',
      siteTab: 'logs',
      add: false,
      runtime: null,
    });
    expect(routeFromHash('#/sites/myapp')).toMatchObject({ site: 'myapp', siteTab: null });
    expect(routeFromHash('#/sites/myapp?tab=directories').siteTab).toBeNull();
    expect(routeFromHash('#/sites/myapp?tab=ssl').siteTab).toBeNull();
    expect(routeFromHash('#/sites?add')).toMatchObject({ site: null, siteTab: null, add: true });
  });
});

describe('slotHref', () => {
  test('sends each runtime to the page that holds it, keeping a tab that page has', () => {
    expect(slotHref(phpSlot('8.4'), 'logs')).toBe('#/php/8.4?tab=logs');
    expect(slotHref('php-8-5')).toBe('#/php/8.5');
    expect(slotHref('mysql', 'settings')).toBe('#/database/mysql?tab=settings');
    expect(slotHref('mysql', 'service')).toBe('#/database/mysql');
    expect(slotHref('phpmyadmin', 'about')).toBe('#/database');
    expect(slotHref('adminer', 'about')).toBe('#/database');
    expect(slotHref('postgresql', 'logs')).toBe('#/database/postgresql?tab=logs');
    expect(slotHref('mailpit', 'logs')).toBe('#/mail');
    expect(slotHref('node-22', 'about')).toBe('#/node');
    expect(slotHref('nginx', 'settings')).toBe('#/runtimes/nginx?tab=settings');
    expect(slotHref('valkey', 'settings')).toBe('#/database/valkey');
  });
});

describe('movedHash', () => {
  const moved = [
    '#/services',
    '#/logs?source=service%3Anginx',
    '#/runtimes/php-8-5',
    '#/runtimes/php-8-5?tab=fpm',
    '#/runtimes/php-8-4?tab=service',
    '#/runtimes/mysql?tab=config',
    '#/runtimes/mysql?tab=service',
    '#/runtimes/phpmyadmin?tab=about',
    '#/runtimes/postgresql?tab=logs',
    '#/runtimes/mailpit?tab=logs',
    '#/runtimes/valkey',
    '#/runtimes/valkey?tab=logs',
    '#/database?tab=settings',
    '#/database?tab=fpm',
  ];

  test('the folded pages and the runtimes with their own page send old links on', () => {
    expect(moved.map(movedHash)).toEqual([
      '#/runtimes',
      '#/settings',
      '#/php/8.5',
      '#/php/8.5?tab=fpm',
      '#/php/8.4',
      '#/database/mysql?tab=config',
      '#/database/mysql',
      '#/database',
      '#/database/postgresql?tab=logs',
      '#/mail',
      '#/database/valkey',
      '#/database/valkey?tab=logs',
      '#/database/mysql?tab=settings',
      '#/database/mysql',
    ]);
  });

  test('a link that still works stays, and a moved link never moves twice', () => {
    expect(movedHash('#/runtimes')).toBeNull();
    expect(movedHash('#/runtimes/nginx?tab=logs')).toBeNull();
    expect(movedHash('#/database')).toBeNull();
    expect(movedHash('#/database/mysql?tab=logs')).toBeNull();
    expect(movedHash('#/php/8.5')).toBeNull();
    expect(movedHash('#/constructor')).toBeNull();
    for (const hash of moved) {
      const target = movedHash(hash);
      expect(target).not.toBeNull();
      expect(movedHash(target ?? '')).toBeNull();
    }
  });
});

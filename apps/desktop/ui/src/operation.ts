import type {
  ApplyResult,
  CatalogRow,
  CatalogUpdate,
  StoreFailure,
  TrustInfo,
  TrustStores,
} from './bridge';

/** The wording of the active-operation line, so tests can pin it. */

export type OperationVerb = 'Installing' | 'Updating' | 'Selecting' | 'Removing';

/** `Installing php 8.5.13-ck1…` — one shape for every lifecycle action. */
export function operationLabel(verb: OperationVerb, name: string, version: string): string {
  return `${verb} ${name} ${version}…`;
}

/** `34 s`, then `1 m 05 s` from the first minute on. */
export function formatElapsed(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds));
  if (whole < 60) {
    return `${whole} s`;
  }
  const minutes = Math.floor(whole / 60);
  const rest = whole % 60;
  return `${minutes} m ${String(rest).padStart(2, '0')} s`;
}

/** The PHP line a site row shows, with the missing-line note. */
export function siteLineText(site: { php_line: string; php_installed: boolean }): string {
  return site.php_installed
    ? `PHP ${site.php_line}`
    : `PHP ${site.php_line} (not installed; the site answers 503)`;
}

/** The one wording for every sync status the window can show. */
export function syncStatusLine(kind: 'hosts' | 'trust', status: string): string {
  if (kind === 'hosts') {
    switch (status) {
      case 'current':
        return 'The hosts file holds the sites’ current block.';
      case 'synced':
        return 'The hosts file now holds the sites’ block.';
      case 'needs_sync':
        return 'The hosts file needs a sync to hold the sites’ lines.';
      default:
        return 'The hosts file’s ck-dev block is broken; fix or remove the markers by hand.';
    }
  }
  switch (status) {
    case 'current':
      return 'This profile’s local CA is trusted by your browsers and the system store; HTTPS on 8443 works.';
    case 'synced':
      return 'The CA is now trusted by your browsers and the system store. Quit and reopen any browser that was open.';
    case 'removed':
      return 'The profile’s local CA is out of the system store and the browser stores.';
    default:
      return 'This profile’s local CA is not trusted yet; trust it once to make HTTPS on 8443 work.';
  }
}

/** `under a minute old`, `3 minutes old`, `2 hours old`; the panel's age line. */
export function catalogAgeText(seconds: number | null): string {
  if (seconds === null) {
    return 'not fetched yet';
  }
  if (seconds < 60) {
    return 'under a minute old';
  }
  if (seconds < 3600) {
    const minutes = Math.floor(seconds / 60);
    return `${minutes} minute${minutes === 1 ? '' : 's'} old`;
  }
  const hours = Math.floor(seconds / 3600);
  return `${hours} hour${hours === 1 ? '' : 's'} old`;
}

/** Dotted numbers first, then the `-ck<N>` revision, as the core orders versions. */
export function compareVersions(a: string, b: string): number {
  const [coreA, revisionA = '0'] = a.split('-ck');
  const [coreB, revisionB = '0'] = b.split('-ck');
  const numbersA = coreA.split('.').map(Number);
  const numbersB = coreB.split('.').map(Number);
  for (let index = 0; index < Math.max(numbersA.length, numbersB.length); index += 1) {
    const difference = (numbersA[index] ?? 0) - (numbersB[index] ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
  return Number(revisionA) - Number(revisionB);
}

/** The slot a version fills: Nginx and MySQL have one each, PHP one per line. */
function slotOf(row: Pick<CatalogRow, 'name' | 'version'>): string {
  return row.name === 'php' ? `php-${row.version.split('.').slice(0, 2).join('.')}` : row.name;
}

/**
 * The one action a Runtimes row offers, with one version per slot (Nginx,
 * MySQL, each PHP line), and the version it moves to:
 * - `update` replaces the slot's version: on the selected row an update
 *   notice starts from, to the notice's newest (so the Installed filter shows
 *   it); on the row a notice points at (even when an old PHP patch already
 *   left it on disk); or on any newer version while the slot is taken;
 * - `install` fills an empty slot;
 * - `null` otherwise: the version in use with no update, an older version
 *   while the slot is taken, or a leftover PHP patch (it can only be
 *   uninstalled).
 */
export type RuntimeRowAction = { kind: 'install' | 'update'; version: string } | null;

export function runtimeRowAction(
  row: Pick<CatalogRow, 'name' | 'version' | 'installed' | 'selected'>,
  updates: CatalogUpdate[],
  rows: Pick<CatalogRow, 'name' | 'version' | 'installed' | 'selected'>[],
): RuntimeRowAction {
  if (updates.some((item) => item.name === row.name && item.newest === row.version)) {
    return { kind: 'update', version: row.version };
  }
  if (row.installed) {
    const from = row.selected
      ? updates.find((item) => item.name === row.name && item.installed === row.version)
      : undefined;
    return from ? { kind: 'update', version: from.newest } : null;
  }
  const occupants = rows.filter(
    (other) => other.installed && other.version !== row.version && slotOf(other) === slotOf(row),
  );
  if (occupants.length === 0) {
    return { kind: 'install', version: row.version };
  }
  const current = occupants.find((other) => other.selected) ?? occupants[0];
  return compareVersions(row.version, current.version) > 0
    ? { kind: 'update', version: row.version }
    : null;
}

/** One update notice: `nginx 1.30.8-ck2 is available — Update`. */
export function updateNotice(update: CatalogUpdate): string {
  return `${update.name} ${update.newest} is available — Update`;
}

/**
 * The first line Apply changes & restart shows, then one per failure. A
 * service that did not come back is never listed as "back".
 */
export function applyLines(result: ApplyResult): string[] {
  const failed = new Set(result.failed.map((failure) => failure.service));
  const back = result.restarted.filter((service) => !failed.has(service));
  const headline = !result.supervisor_was_running
    ? 'CK Dev engine: started'
    : result.restarted.length === 0
      ? 'CK Dev engine: restarted; nothing was running'
      : back.length === 0
        ? 'CK Dev engine: restarted; nothing came back'
        : `CK Dev engine: restarted; back: ${back.join(', ')}`;
  return [
    headline,
    ...result.failed.map((failure) => `Could not bring back ${failure.service}: ${failure.reason}`),
  ];
}

/** The site row's certificate badge: a real date, or the honest absence. */
export function certificateExpiryText(expires: number | null, now = Date.now()): string {
  if (expires === null) {
    return 'no certificate yet';
  }
  const date = new Date(expires * 1000).toISOString().slice(0, 10);
  return expires * 1000 <= now ? `certificate expired ${date}` : `certificate expires ${date}`;
}

/** One store's verdict as a word. */
function trustWord(status: string): string {
  switch (status) {
    case 'current':
      return 'current';
    case 'needs_sync':
      return 'needs sync';
    case 'unknown':
      return 'cannot be read or was refused';
    default:
      return 'not installed';
  }
}

/** `a, b and c`, for a sentence. */
function joinWords(items: string[]): string {
  if (items.length <= 1) {
    return items.join('');
  }
  return `${items.slice(0, -1).join(', ')} and ${items[items.length - 1]}`;
}

/**
 * The trust row's sentence: what is trusted where, in the owner's words
 * ("trusted in your browsers, missing from the system store"). Every store
 * is named; a Firefox with no profiles is not a gap.
 */
export function trustSummaryText(stores: TrustStores): string {
  const missing: string[] = [];
  if (stores.system !== 'current') {
    missing.push('the system store');
  }
  for (const store of stores.nss) {
    if (store.status !== 'current') {
      missing.push(store.label === 'browsers' ? 'your browsers' : store.label);
    }
  }
  if (
    stores.firefox_profiles.profiles > 0 &&
    stores.firefox_profiles.trusted < stores.firefox_profiles.profiles
  ) {
    missing.push('Firefox');
  }
  if (missing.length === 0) {
    return 'The CA is trusted in the system store and every browser store.';
  }
  const trustedSomewhere =
    stores.system === 'current' ||
    stores.nss.some((store) => store.status === 'current') ||
    stores.firefox_profiles.trusted > 0;
  return trustedSomewhere
    ? `The CA is trusted in some stores, but not in ${joinWords(missing)}.`
    : `The CA is not trusted yet in ${joinWords(missing)}.`;
}

/** The per-store detail under the trust sentence. */
export function trustStoreText(stores: TrustStores): string {
  const parts = [`system store: ${trustWord(stores.system)}`];
  for (const store of stores.nss) {
    parts.push(`${store.label}: ${trustWord(store.status)}`);
  }
  const firefox = stores.firefox_profiles;
  parts.push(
    firefox.profiles === 0
      ? 'Firefox: no profile found'
      : `Firefox: ${firefox.trusted} of ${firefox.profiles} profile(s) trust the CA`,
  );
  return parts.join(' · ');
}

/**
 * Whether Remove CA has anything to take out: the system store holds a CA
 * under our name, or any browser store or Firefox profile does. A partial
 * or stale trust is exactly the state a user may want to clear.
 */
export function trustRemovable(trust: TrustInfo | null): boolean {
  if (trust === null) {
    return false;
  }
  const stores = trust.stores;
  return (
    stores.system !== 'not_installed' ||
    stores.nss.some((store) => store.status === 'current' || store.status === 'needs_sync') ||
    stores.firefox_profiles.trusted > 0
  );
}

/**
 * A trust sync's or removal's result: the status line, then one line per
 * user store that could not be changed (each store is best-effort, so the
 * others and the system store were).
 */
export function trustResultText(result: { status: string; failed?: StoreFailure[] }): string {
  return [
    syncStatusLine('trust', result.status),
    ...(result.failed ?? []).map((failure) => `Not changed: ${failure.store}: ${failure.reason}`),
  ].join(' ');
}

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

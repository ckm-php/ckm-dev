import type {
  ApplyResult,
  Bridge,
  SetupResult,
  StoreFailure,
  SyncInfo,
  TrustInfo,
} from '../bridge';

/** The hosts file and the local CA together: still loading, all in place, or something not. */
export type IntegrationState = 'checking' | 'ready' | 'needs_repair';

/** Until the first HTTPS site, the CA needs no repair. */
export const TRUST_NOT_NEEDED = 'not_needed';

type TrustWord = Pick<TrustInfo, 'status'> & Partial<Pick<TrustInfo, 'ca_key_missing'>>;

/** Both null while loading. */
export function integrationState(hosts: string | null, trust: TrustWord | null): IntegrationState {
  if (hosts === null || trust === null) return 'checking';
  if (trust.ca_key_missing) return 'needs_repair';
  const trustReady = trust.status === 'current' || trust.status === TRUST_NOT_NEEDED;
  return hosts === 'current' && trustReady ? 'ready' : 'needs_repair';
}

/** The pill for a state: its colour and its one word. */
export function integrationPill(state: IntegrationState): {
  status: 'running' | 'starting' | 'unknown';
  label: string;
} {
  switch (state) {
    case 'ready':
      return { status: 'running', label: 'Ready' };
    case 'needs_repair':
      return { status: 'starting', label: 'Needs repair' };
    case 'checking':
      return { status: 'unknown', label: 'Checking…' };
  }
}

/** The one line under the pill; `trust` tells whether HTTPS is part of it yet. */
export function integrationLine(state: IntegrationState, trust: TrustWord | null = null): string {
  switch (state) {
    case 'ready':
      return trust?.status === TRUST_NOT_NEEDED
        ? 'Your .test sites open in every browser over HTTP; no site uses HTTPS yet.'
        : 'Your .test sites open in every browser, over HTTPS too.';
    case 'needs_repair':
      return trust?.ca_key_missing
        ? 'The local CA has lost its key. Repair HTTPS makes a new one; your password may be asked for once.'
        : 'Repair fixes it; your password may be asked for once.';
    case 'checking':
      return 'Checking…';
  }
}

function storeWord(status: string): string {
  switch (status) {
    case 'current':
      return 'trusted';
    case 'needs_sync':
      return 'needs repair';
    case 'unknown':
      return 'cannot be read';
    default:
      return 'not trusted';
  }
}

function capitalized(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

/** The hosts file's line in the Details list. */
export function hostsDetail(hosts: string): string {
  switch (hosts) {
    case 'current':
      return 'Hosts file: up to date';
    case 'needs_sync':
      return 'Hosts file: needs repair';
    default:
      return 'Hosts file: its CK Dev block is damaged; fix it by hand';
  }
}

/** The labels Firefox profile failures start with. */
const FIREFOX_ROOTS = ['firefox', 'snap:firefox', 'flatpak:org.mozilla.firefox'];

function isFirefox(store: string): boolean {
  return FIREFOX_ROOTS.some((root) => store === root || store.startsWith(`${root} (`));
}

function withReasons(line: string, failures: StoreFailure[]): string {
  const reasons = [...new Set(failures.map((failure) => failure.reason))];
  return reasons.length > 0 ? `${line} — ${reasons.join('; ')}` : line;
}

/** Explains an untrusted store under a Ready pill. */
export function trustNeedDetail(trust: Pick<TrustInfo, 'status'>): string[] {
  return trust.status === TRUST_NOT_NEEDED ? ['Local CA: not needed until a site uses HTTPS'] : [];
}

/** A failure that matches no store line gets its own. */
export function trustDetails(
  trust: Pick<TrustInfo, 'stores'>,
  failed: StoreFailure[] = [],
): string[] {
  const { stores } = trust;
  const firefox = stores.firefox_profiles;
  const nssLabels = new Set(stores.nss.map((store) => store.label));
  const firefoxLine =
    firefox.profiles === 0
      ? 'Firefox: no profile found'
      : `Firefox: ${firefox.trusted} of ${firefox.profiles} profiles trusted`;
  return [
    `System store: ${storeWord(stores.system)}`,
    ...stores.nss.map((store) =>
      withReasons(
        `${capitalized(store.label)}: ${storeWord(store.status)}`,
        failed.filter((failure) => failure.store === store.label),
      ),
    ),
    withReasons(
      firefoxLine,
      failed.filter((failure) => !nssLabels.has(failure.store) && isFirefox(failure.store)),
    ),
    ...failed
      .filter((failure) => !nssLabels.has(failure.store) && !isFirefox(failure.store))
      .map((failure) => `${capitalized(failure.store)}: ${failure.reason}`),
  ];
}

/** The SSL tab's one trust line. */
export function trustLine(trust: Pick<TrustInfo, 'status'> | null): string {
  if (trust === null) return 'Checking…';
  switch (trust.status) {
    case 'current':
      return 'Trusted by this computer and your browsers.';
    case 'not_installed':
    case TRUST_NOT_NEEDED:
      return 'Not trusted yet. Repair it in Settings.';
    default:
      return 'Not trusted everywhere. Repair it in Settings.';
  }
}

/** Whether some store holds the CA, so Remove CA has something to take out. */
export function trustRemovable(trust: TrustInfo | null): boolean {
  if (trust === null) return false;
  const { stores } = trust;
  return (
    stores.system !== 'not_installed' ||
    stores.nss.some((store) => store.status === 'current' || store.status === 'needs_sync') ||
    stores.firefox_profiles.trusted > 0
  );
}

function notChanged(failed: StoreFailure[] | undefined): string {
  return failed && failed.length > 0
    ? ` Not changed: ${failed.map((failure) => failure.store).join(', ')}.`
    : '';
}

/** Browser stores re-sync without a prompt, so `elevated` alone misses such repairs. */
export function repairResultText(result: SetupResult, neededRepair: boolean): string {
  const head = neededRepair || result.elevated ? 'Repaired.' : 'Nothing needed repair.';
  return `${head}${notChanged(result.failed)}`;
}

/** The Repair button's words; it names HTTPS while a new CA is needed. */
export function repairLabel(trust: TrustWord | null): string {
  return trust?.ca_key_missing ? 'Repair HTTPS' : 'Repair';
}

/** The one Repair of Settings and the Dashboard, behind at most one password prompt. */
export function runRepair(
  bridge: Pick<Bridge, 'systemSetup' | 'repairHttps'>,
  trust: TrustWord | null,
): Promise<SetupResult> {
  return trust?.ca_key_missing ? bridge.repairHttps() : bridge.systemSetup();
}

/** What Remove CA did. */
export function trustRemovedText(result: SyncInfo): string {
  return `The local CA is removed.${notChanged(result.failed)}`;
}

/** What Restart everything did: the first line, then one line per service that did not return. */
export function restartLines(result: ApplyResult): string[] {
  const failed = new Set(result.failed.map((failure) => failure.service));
  const back = result.restarted.filter((service) => !failed.has(service));
  const headline = !result.supervisor_was_running
    ? 'Engine started.'
    : back.length === 0
      ? 'Engine restarted.'
      : `Engine restarted; back: ${back.join(', ')}.`;
  return [
    headline,
    ...result.failed.map((failure) => `${failure.service} did not come back: ${failure.reason}`),
  ];
}

/** A site row's PHP line. */
export function siteLineText(site: { php_line: string; php_installed: boolean }): string {
  return site.php_installed ? `PHP ${site.php_line}` : `PHP ${site.php_line} (not installed)`;
}

/** The site's certificate: its expiry date, or when it will exist. */
export function certificateText(expires: number | null, now = Date.now()): string {
  if (expires === null) return 'Made at the next start.';
  const date = new Date(expires * 1000).toISOString().slice(0, 10);
  return expires * 1000 <= now ? `Expired ${date}.` : `Expires ${date}.`;
}

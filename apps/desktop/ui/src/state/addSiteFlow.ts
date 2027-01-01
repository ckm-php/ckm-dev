import {
  startSiteServices,
  type Bridge,
  type CatalogListing,
  type RewritePresetId,
  type SiteInfo,
} from '../bridge';
import { mapError, type MappedError } from './errorMap';
import { TRUST_NOT_NEEDED } from './repairText';
import { phpLineOf } from './siteForm';

/**
 * One-click Add site: save, install, hosts and CA (one prompt at most), restart, Open.
 * Each step re-reads state, so reruns are safe and Retry resumes at the failed step.
 */

export type StepId = 'save' | 'install' | 'setup' | 'restart';
export type StepStatus = 'pending' | 'running' | 'done' | 'failed';

const STEP_IDS: readonly StepId[] = ['save', 'install', 'setup', 'restart'];

export interface FlowStep {
  id: StepId;
  status: StepStatus;
  note: string | null;
  /** Something skipped that does not stop the site. */
  warning: string | null;
  error: MappedError | null;
}

export interface AddSiteRequest {
  slug: string;
  root: string;
  phpLine: string;
  rewrite: RewritePresetId;
  /** Empty serves `root`. */
  webDir: string;
  https: boolean;
  /** Creates a folder with a starter page. */
  starter: boolean;
}

export interface FlowState {
  request: AddSiteRequest;
  steps: FlowStep[];
  site: SiteInfo | null;
}

/** Narrow slice for fakes. */
export type FlowBridge = Pick<
  Bridge,
  | 'sites'
  | 'siteAdd'
  | 'siteScaffold'
  | 'installed'
  | 'catalog'
  | 'refreshCatalog'
  | 'installRuntime'
  | 'systemSetup'
  | 'applyRestart'
  | 'startAll'
  | 'startService'
  | 'status'
>;

export function createFlow(request: AddSiteRequest): FlowState {
  return {
    request,
    steps: STEP_IDS.map((id) => ({
      id,
      status: 'pending',
      note: null,
      warning: null,
      error: null,
    })),
    site: null,
  };
}

/** Each step's line in the list. */
export function stepLabel(id: StepId, request: AddSiteRequest): string {
  switch (id) {
    case 'save':
      return request.starter
        ? `Create ${request.slug}.test with a starter page`
        : `Add ${request.slug}.test`;
    case 'install':
      return `Install Nginx and PHP ${request.phpLine} if needed`;
    case 'setup':
      return 'Set up the hosts file and local certificate authority';
    case 'restart':
      return 'Start the services';
  }
}

/** The hint a step shows before it is done. */
export function stepHint(id: StepId): string | null {
  return id === 'setup' ? 'Your password may be asked for once.' : null;
}

function nextStep(state: FlowState): StepId | null {
  return state.steps.find((step) => step.status !== 'done')?.id ?? null;
}

export function isDone(state: FlowState): boolean {
  return nextStep(state) === null;
}

export function failedStep(state: FlowState): FlowStep | null {
  return state.steps.find((step) => step.status === 'failed') ?? null;
}

function update(state: FlowState, id: StepId, patch: Partial<FlowStep>): FlowState {
  return {
    ...state,
    steps: state.steps.map((step) => (step.id === id ? { ...step, ...patch } : step)),
  };
}

function phpServiceId(line: string): string {
  return `php-${line.replace('.', '-')}`;
}

/** From the cache or one refresh. */
async function newestPhp(bridge: FlowBridge, line: string): Promise<string> {
  const listing: CatalogListing = (await bridge.catalog()) ?? (await bridge.refreshCatalog());
  const newest = listing.runtimes.find(
    (row) => row.name === 'php' && row.newest && phpLineOf(row.version) === line,
  );
  if (newest === undefined) {
    throw new Error(`the catalog offers no PHP ${line} for this computer`);
  }
  return newest.version;
}

interface StepResult {
  note: string;
  warning?: string | null;
  site?: SiteInfo;
}

async function save(request: AddSiteRequest, bridge: FlowBridge): Promise<StepResult> {
  // A site saved by an earlier run with the same settings is this one.
  const { slug, root, phpLine, rewrite, webDir, https } = request;
  const existing = (await bridge.sites()).find((site) => site.slug === request.slug);
  if (existing) {
    if (existing.root !== root) {
      throw new Error(`a site named ${slug} already uses ${existing.root}; pick another name`);
    }
    if (
      existing.php_line !== phpLine ||
      existing.rewrite.preset !== rewrite ||
      existing.web_dir !== webDir ||
      existing.https !== https
    ) {
      throw new Error(
        `a site named ${slug} already exists with other settings, so change them on its page`,
      );
    }
    return { note: 'Already in your sites.', site: existing };
  }
  const site = request.starter
    ? await bridge.siteScaffold(slug, root, phpLine, rewrite, webDir, https)
    : await bridge.siteAdd(slug, root, phpLine, rewrite, webDir, https);
  return {
    note: request.starter ? 'Saved, with a starter page.' : 'Saved to your sites.',
    site,
  };
}

async function install(request: AddSiteRequest, bridge: FlowBridge): Promise<StepResult> {
  const installed = await bridge.installed();
  const done: string[] = [];
  if (!installed.some((row) => row.name === 'nginx')) {
    const result = await bridge.installRuntime('nginx', null);
    done.push(`Nginx ${result.version}`);
  }
  const line = request.phpLine;
  if (!installed.some((row) => row.name === 'php' && phpLineOf(row.version) === line)) {
    const result = await bridge.installRuntime('php', await newestPhp(bridge, line));
    done.push(`PHP ${result.version}`);
  }
  return {
    note:
      done.length === 0
        ? `Nginx and PHP ${line} are already installed.`
        : `Installed ${done.join(' and ')}.`,
  };
}

async function setup(_request: AddSiteRequest, bridge: FlowBridge): Promise<StepResult> {
  const result = await bridge.systemSetup();
  const warning =
    result.failed.length === 0
      ? null
      : `Not changed: ${result.failed.map((failure) => `${failure.store} (${failure.reason})`).join(', ')}.`;
  // All HTTP: hosts only; the CA waits for HTTPS.
  const done =
    result.trust === TRUST_NOT_NEEDED
      ? 'The hosts file is set up.'
      : 'The hosts file and the local certificate authority are set up.';
  return {
    note: result.elevated ? done : 'Already set up.',
    warning,
  };
}

async function restart(request: AddSiteRequest, bridge: FlowBridge): Promise<StepResult> {
  // A first run starts everything needed; later runs only what serves this site.
  const applied = await bridge.applyRestart();
  let status;
  let reasons: string[] = [];
  if (applied.first_run) {
    status = await bridge.startAll();
  } else {
    const failed = await startSiteServices(bridge, request.slug, applied.services);
    reasons = failed.map(({ service, reason }) => `${service}: ${reason}`);
    status = await bridge.status();
  }
  const wanted = ['nginx', phpServiceId(request.phpLine)];
  const notRunning = wanted.filter(
    (id) => !status.services.some((service) => service.id === id && service.state === 'running'),
  );
  if (notRunning.length > 0) {
    const why = reasons.length > 0 ? reasons.join('; ') : 'its log under Runtimes says why';
    throw new Error(`${notRunning.join(' and ')} did not start; ${why}`);
  }
  return { note: `Nginx and PHP ${request.phpLine} are running.` };
}

const RUN: Record<StepId, (request: AddSiteRequest, bridge: FlowBridge) => Promise<StepResult>> = {
  save,
  install,
  setup,
  restart,
};

/** Stops at the first failure; call again with the state to retry. */
export async function runFlow(
  start: FlowState,
  bridge: FlowBridge,
  onChange: (state: FlowState) => void = () => {},
): Promise<FlowState> {
  let state = start;
  for (let id = nextStep(state); id !== null; id = nextStep(state)) {
    state = update(state, id, { status: 'running', error: null, warning: null });
    onChange(state);
    try {
      const result = await RUN[id](state.request, bridge);
      state = update(state, id, {
        status: 'done',
        note: result.note,
        warning: result.warning ?? null,
      });
      if (result.site) state = { ...state, site: result.site };
    } catch (reason: unknown) {
      state = update(state, id, { status: 'failed', error: mapError(reason) });
      onChange(state);
      return state;
    }
    onChange(state);
  }
  return state;
}

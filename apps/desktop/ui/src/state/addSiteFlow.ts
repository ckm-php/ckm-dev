import type { Bridge, CatalogListing, RewritePresetId, SiteInfo } from '../bridge';
import { compareVersions } from '../operation';
import { mapError, type MappedError } from './errorMap';
import { TRUST_NOT_NEEDED } from './repairText';
import { phpLineOf } from './siteForm';

/**
 * The one-click Add site flow: save the site, install what it lacks, set up
 * the hosts file and the local CA (at most one password prompt), restart and start
 * the services, then Open. Each step re-reads the app's state before acting,
 * so running it again is safe; a failed step keeps the ones before it done,
 * and Retry resumes from the step that failed.
 */

export type StepId = 'save' | 'install' | 'setup' | 'restart';
export type StepStatus = 'pending' | 'running' | 'done' | 'failed';

const STEP_IDS: readonly StepId[] = ['save', 'install', 'setup', 'restart'];

export interface FlowStep {
  id: StepId;
  status: StepStatus;
  /** What the step did, once done. */
  note: string | null;
  /** Something the step could not do that does not stop the site (a browser store). */
  warning: string | null;
  error: MappedError | null;
}

export interface AddSiteRequest {
  slug: string;
  root: string;
  phpLine: string;
  rewrite: RewritePresetId;
  /** The running directory inside `root`, `/`-separated; `''` serves `root` itself. */
  webDir: string;
  /** The site gets a certificate and answers over HTTPS too. */
  https: boolean;
  /** Creates the folder and a starter page instead of adding an existing project. */
  starter: boolean;
}

export interface FlowState {
  request: AddSiteRequest;
  steps: FlowStep[];
  /** The saved site, once the save step is done. */
  site: SiteInfo | null;
}

/** The bridge calls the flow makes; a narrow slice, so tests can fake it. */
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

/** The first step that is not done, or null when the site is ready. */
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

/** The PHP service id of a line: `8.5` runs as `php-8-5`. */
function phpServiceId(line: string): string {
  return `php-${line.replace('.', '-')}`;
}

/** The newest catalog version of a PHP line, from the cache or one refresh. */
async function newestPhp(bridge: FlowBridge, line: string): Promise<string> {
  const listing: CatalogListing = (await bridge.catalog()) ?? (await bridge.refreshCatalog());
  const versions = listing.runtimes
    .filter((row) => row.name === 'php' && phpLineOf(row.version) === line)
    .map((row) => row.version)
    .sort(compareVersions);
  const newest = versions[versions.length - 1];
  if (newest === undefined) {
    throw new Error(`the catalog offers no PHP ${line} for this computer`);
  }
  return newest;
}

interface StepResult {
  note: string;
  warning?: string | null;
  site?: SiteInfo;
}

async function save(request: AddSiteRequest, bridge: FlowBridge): Promise<StepResult> {
  // A site an earlier run saved, with the same folder and settings, is this site.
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
  // With every site on HTTP the setup is the hosts file alone; the CA waits for an HTTPS site.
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
  // Apply renders the new site's config and certificate; Start all then starts what sites need.
  await bridge.applyRestart();
  const status = await bridge.startAll();
  const wanted = ['nginx', phpServiceId(request.phpLine)];
  const notRunning = wanted.filter(
    (id) => !status.services.some((service) => service.id === id && service.state === 'running'),
  );
  if (notRunning.length > 0) {
    throw new Error(`${notRunning.join(' and ')} did not start; its log under Runtimes says why`);
  }
  return { note: `Nginx and PHP ${request.phpLine} are running.` };
}

const RUN: Record<StepId, (request: AddSiteRequest, bridge: FlowBridge) => Promise<StepResult>> = {
  save,
  install,
  setup,
  restart,
};

/**
 * Runs the flow from its first step that is not done, reporting each change.
 * Stops at the first failure, leaving that step `failed` with its error;
 * calling it again with the returned state retries from there.
 */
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

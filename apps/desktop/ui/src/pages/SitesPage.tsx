import { useCallback, useEffect, useEffectEvent, useRef, useState } from 'react';
import type { Bridge, InstalledInfo, SiteDetect, SiteInfo } from '../bridge';
import {
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  PageHeader,
  StatusPill,
  StepList,
  Switch,
  useToast,
} from '../components';
import { ExternalLink, Folder, Globe, Plus, RotateCw } from '../components/icons';
import { pageHref, siteHref } from '../nav';
import {
  createFlow,
  failedStep,
  isDone,
  stepHint,
  stepLabel,
  type FlowState,
} from '../state/addSiteFlow';
import { useAddSiteFlow, type AddSiteFlowStore } from '../state/addSiteFlowStore';
import { mapError, type MappedError } from '../state/errorMap';
import { integrationState, siteLineText } from '../state/repairText';
import {
  defaultPhpLine,
  detectedChoice,
  folderProblemText,
  phpChoices,
  phpLineOf,
  runningDirChoices,
  slugFromFolder,
  slugProblem,
  type PhpChoice,
} from '../state/siteForm';

interface SitesPageProps {
  bridge: Bridge;
  /** `#/sites?add`: open the form and the folder picker. */
  addRequested: boolean;
  /** The Add site flow, held by App so it outlives this page. */
  flowStore: AddSiteFlowStore;
}

/** The installed PHP lines, each once. */
function installedLines(installed: InstalledInfo[]): string[] {
  return [
    ...new Set(installed.filter((row) => row.name === 'php').map((row) => phpLineOf(row.version))),
  ];
}

/**
 * The sites this profile serves, each row opening its details, and the one-click Add site: the
 * folder picker opens first (its running directory and routing are suggested, under More
 * options), press Add, and the flow saves the site, installs what it lacks, sets up hosts and
 * HTTPS and starts the services, ending on an Open button. A small banner points to Settings when
 * the hosts file or the local CA needs repair.
 */
export function SitesPage({ bridge, addRequested, flowStore }: SitesPageProps) {
  const toast = useToast();
  const [sites, setSites] = useState<SiteInfo[] | null>(null);
  const [choices, setChoices] = useState<PhpChoice[]>([]);
  const [error, setError] = useState<MappedError | null>(null);
  const [formOpen, setFormOpen] = useState<boolean | null>(null);
  const [root, setRoot] = useState('');
  const [slug, setSlug] = useState('');
  const [slugEdited, setSlugEdited] = useState(false);
  const [line, setLine] = useState('');
  const [frontController, setFrontController] = useState(false);
  const [webDir, setWebDir] = useState('');
  const [https, setHttps] = useState(true);
  // The detect of the folder in the field; null until one answers for it.
  const [detect, setDetect] = useState<SiteDetect | null>(null);
  const [repair, setRepair] = useState(false);
  const { flow, busy: flowBusy, runs } = useAddSiteFlow(flowStore);
  const requestRef = useRef(0);
  const detectRef = useRef(0);
  const chooseRef = useRef<HTMLButtonElement>(null);
  // The picker opens once per Add request, never again when the effect re-runs (StrictMode).
  const pickedRef = useRef(false);

  // Only the newest reply is applied, so a refresh already in flight cannot overwrite the list
  // an action just changed. The catalog is read from the cache; only a computer that never
  // fetched it asks the network once, so the PHP select can offer lines to install.
  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    const catalog = bridge
      .catalog()
      .then((cached) => cached ?? bridge.refreshCatalog())
      .catch(() => null);
    return Promise.all([bridge.sites(), bridge.installed(), catalog]).then(
      ([found, installed, listing]) => {
        if (requestRef.current !== request) return;
        setSites(found);
        const catalogLines = (listing?.runtimes ?? [])
          .filter((row) => row.name === 'php')
          .map((row) => phpLineOf(row.version));
        const next = phpChoices(installedLines(installed), catalogLines);
        setChoices(next);
        setLine((current) =>
          next.some((choice) => choice.line === current) ? current : defaultPhpLine(next),
        );
      },
      (reason: unknown) => {
        if (requestRef.current === request) setError(mapError(reason));
      },
    );
  }, [bridge]);

  // Again after each finished Add site run, which may have saved a site or installed PHP.
  useEffect(() => {
    void refresh();
  }, [refresh, runs]);

  // The trust read can take seconds, so the banner loads on its own and shows only once both
  // reads have answered; a failed read shows nothing here (Settings has the full card).
  useEffect(() => {
    let live = true;
    Promise.all([bridge.hostsStatus(), bridge.trustStatus()]).then(
      ([hosts, trust]) => {
        if (live) setRepair(integrationState(hosts.status, trust) === 'needs_repair');
      },
      () => {
        if (live) setRepair(false);
      },
    );
    return () => {
      live = false;
    };
  }, [bridge, runs]);

  // `#/sites?add` opens the form (adjusted while rendering, not in an effect), then focus moves
  // to Browse.
  const [addSeen, setAddSeen] = useState(false);
  if (addRequested !== addSeen) {
    setAddSeen(addRequested);
    if (addRequested) setFormOpen(true);
  }

  // A new folder drops the last detect; its own answer, when it comes, preselects the running
  // directory and the routing.
  const changeRoot = (value: string) => {
    detectRef.current += 1;
    setRoot(value);
    setDetect(null);
    setWebDir('');
    if (!slugEdited) setSlug(slugFromFolder(value));
  };

  // Read-only, and only a hint: a folder that cannot be read leaves the form as it is.
  const detectFolder = (folder: string) => {
    const path = folder.trim();
    if (path === '') return;
    const request = ++detectRef.current;
    bridge.siteDetect(path).then(
      (found) => {
        if (detectRef.current !== request) return;
        const choice = detectedChoice(found);
        setDetect(found);
        setWebDir(choice.webDir);
        setFrontController(choice.frontController);
      },
      () => {},
    );
  };

  // The native dialog only chooses; validation stays in `ck_core::site`.
  const chooseFolder = async () => {
    try {
      const picked = await bridge.pickFolder();
      if (picked !== null) {
        changeRoot(picked);
        detectFolder(picked);
      }
    } catch (reason: unknown) {
      setError(mapError(reason));
    }
  };

  // An explicit Add request replaces a finished flow still on show (a running one stays) and
  // opens the folder picker, unless a flow still runs.
  const pickForRequest = useEffectEvent(() => {
    flowStore.close();
    chooseRef.current?.focus();
    if (pickedRef.current || flowBusy) return;
    pickedRef.current = true;
    void chooseFolder();
  });
  useEffect(() => {
    if (!addRequested) {
      pickedRef.current = false;
      return;
    }
    pickForRequest();
  }, [addRequested]);

  // The header and empty-state buttons: the form, with the picker already open over it.
  const startAdd = () => {
    setFormOpen(true);
    void chooseFolder();
  };

  const resetForm = () => {
    setRoot('');
    setSlug('');
    setSlugEdited(false);
    setFrontController(false);
    setWebDir('');
    setHttps(true);
    setDetect(null);
    detectRef.current += 1;
  };

  // Started from the click only (never an effect); the store runs one flow at a time, so one
  // press adds one site.
  const runFrom = (start: FlowState) => {
    if (flowBusy) return;
    setError(null);
    void flowStore.run(start, bridge);
  };

  const submit = (starter: boolean) => {
    runFrom(
      createFlow({
        slug: slug.trim(),
        root: root.trim(),
        phpLine: line,
        frontController,
        webDir,
        https,
        starter,
      }),
    );
  };

  const closeFlow = () => {
    flowStore.close();
    setFormOpen(false);
    resetForm();
  };

  const openSite = async (target: string) => {
    try {
      const url = await bridge.siteOpen(target);
      toast.show({ kind: 'success', text: `Opened ${url} in your browser.` });
    } catch (reason: unknown) {
      setError(mapError(reason));
    }
  };

  const problem = slug.trim() === '' ? null : slugProblem(slug.trim());
  const canAdd =
    root.trim() !== '' && slug.trim() !== '' && problem === null && line !== '' && !flowBusy;
  const moreSummary = [
    webDir === '' ? 'Serves the site directory' : `Serves ${webDir}`,
    frontController ? 'all requests to index.php' : 'files as they are',
    https ? 'HTTPS on' : 'HTTP only',
  ].join(' · ');
  const showForm = flow === null && (formOpen ?? (sites !== null && sites.length === 0));

  return (
    <>
      <PageHeader
        title="Sites"
        subtitle="Each site answers at name.test."
        actions={
          !showForm &&
          flow === null && (
            <Button variant="primary" icon={Plus} onClick={startAdd}>
              Add site
            </Button>
          )
        }
      />
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {repair && sites !== null && sites.length > 0 && (
        <Banner
          kind="warning"
          title="The hosts file or HTTPS needs repair"
          actions={
            <a className="btn btn-secondary btn-sm" href={pageHref('settings')}>
              Open Settings
            </a>
          }
        />
      )}

      {flow && (
        <FlowCard
          flow={flow}
          busy={flowBusy}
          onRetry={() => runFrom(flow)}
          onClose={closeFlow}
          onOpen={(target) => void openSite(target)}
        />
      )}

      {showForm && (
        <Card title="Add a site" aria-label="Add a site">
          <form
            onSubmit={(event) => {
              event.preventDefault();
              if (canAdd) submit(false);
            }}
          >
            <div className="form-grid">
              <label className="field field-wide">
                Site directory
                <span className="input-with-button">
                  <input
                    className="input"
                    value={root}
                    onChange={(event) => changeRoot(event.target.value)}
                    onBlur={() => {
                      if (detect === null) detectFolder(root);
                    }}
                    placeholder="/home/you/code/myapp"
                    autoComplete="off"
                    spellCheck={false}
                  />
                  <Button ref={chooseRef} icon={Folder} onClick={() => void chooseFolder()}>
                    Browse…
                  </Button>
                </span>
              </label>
              <label className="field">
                Name
                <span className="input-with-suffix">
                  <input
                    className="input"
                    value={slug}
                    onChange={(event) => {
                      setSlug(event.target.value);
                      setSlugEdited(true);
                    }}
                    aria-invalid={problem !== null}
                    aria-describedby="site-name-hint"
                    placeholder="myapp"
                    autoComplete="off"
                    spellCheck={false}
                  />
                  <span className="input-suffix" aria-hidden="true">
                    .test
                  </span>
                </span>
                <span
                  id="site-name-hint"
                  className={problem ? 'field-hint field-error' : 'field-hint'}
                >
                  {problem ?? 'Lowercase letters, digits and -.'}
                </span>
              </label>
              <label className="field">
                PHP version
                <select
                  className="input"
                  value={line}
                  onChange={(event) => setLine(event.target.value)}
                >
                  {choices.length === 0 && <option value="">No PHP version available</option>}
                  {choices.map((choice) => (
                    <option key={choice.line} value={choice.line}>
                      {choice.label}
                    </option>
                  ))}
                </select>
                <span className="field-hint">
                  {choices.find((choice) => choice.line === line)?.installed === false
                    ? 'Add installs it first.'
                    : 'You can change it later.'}
                </span>
              </label>
              <details className="field-wide site-more">
                <summary>
                  More options <span className="site-more-summary">{moreSummary}</span>
                </summary>
                <div className="form-grid site-more-body">
                  <label className="field">
                    Running directory
                    <select
                      className="input"
                      value={webDir}
                      onChange={(event) => setWebDir(event.target.value)}
                    >
                      {runningDirChoices(detect?.subfolders ?? [], webDir).map((choice) => (
                        <option key={choice.value} value={choice.value}>
                          {choice.label}
                        </option>
                      ))}
                    </select>
                    <span className="field-hint">The folder the site serves, such as public.</span>
                  </label>
                  <label className="field field-check field-wide">
                    <input
                      type="checkbox"
                      checked={frontController}
                      onChange={(event) => setFrontController(event.target.checked)}
                    />
                    Route all requests to index.php (Laravel, Symfony)
                  </label>
                  <div className="field-wide">
                    <Switch
                      label="SSL"
                      description="Also serve the site over HTTPS with a local certificate."
                      checked={https}
                      onChange={setHttps}
                    />
                  </div>
                </div>
              </details>
            </div>
            <div className="form-actions">
              <Button type="submit" variant="primary" icon={Plus} disabled={!canAdd}>
                Add site
              </Button>
              <Button disabled={!canAdd} onClick={() => submit(true)}>
                Create starter site
              </Button>
              {sites !== null && sites.length > 0 && (
                <Button variant="ghost" onClick={() => setFormOpen(false)}>
                  Cancel
                </Button>
              )}
            </div>
            <p className="form-note">
              Add installs what the site needs and starts it; your password may be asked for once.
              Create starter site also makes the folder with a starter page.
            </p>
          </form>
        </Card>
      )}

      {sites !== null && sites.length > 0 && (
        <Card title="Your sites" aria-label="Your sites" flush>
          <ul className="list">
            {sites.map((site) => (
              <ListRow
                key={site.slug}
                icon={Globe}
                title={site.domain}
                href={siteHref(site.slug)}
                subtitle={
                  <>
                    <span className="mono">{site.web_root}</span> · {siteLineText(site)}
                  </>
                }
                trailing={
                  <>
                    {site.folder_missing && (
                      <StatusPill status="failed" label={folderProblemText(site)?.label} />
                    )}
                    <Button
                      size="sm"
                      icon={ExternalLink}
                      aria-label={`Open ${site.domain}`}
                      onClick={() => void openSite(site.slug)}
                    >
                      Open
                    </Button>
                  </>
                }
              />
            ))}
          </ul>
        </Card>
      )}

      {sites !== null && sites.length === 0 && !showForm && flow === null && (
        <EmptyState
          icon={Globe}
          title="No sites yet"
          hint="Add a site directory and CK Dev serves it at name.test."
          action={
            <Button variant="primary" icon={Plus} onClick={startAdd}>
              Add site
            </Button>
          }
        />
      )}
    </>
  );
}

interface FlowCardProps {
  flow: FlowState;
  busy: boolean;
  onRetry: () => void;
  onClose: () => void;
  onOpen: (slug: string) => void;
}

/** The running Add site flow: one row per step, then Open or Retry. */
function FlowCard({ flow, busy, onRetry, onClose, onOpen }: FlowCardProps) {
  const domain = `${flow.request.slug}.test`;
  const failed = failedStep(flow);
  const done = isDone(flow);
  const title = done
    ? `${domain} is ready`
    : failed
      ? `${domain} is not ready yet`
      : `Adding ${domain}…`;
  return (
    <Card title={title} aria-label="Add site progress">
      <StepList
        label={`Steps to add ${domain}`}
        steps={flow.steps.map((step) => ({
          id: step.id,
          label: stepLabel(step.id, flow.request),
          status: step.status,
          note: step.status === 'done' ? step.note : stepHint(step.id),
          warning: step.warning,
          error: step.error?.text ?? null,
        }))}
      />
      {failed?.error && failed.error.details !== failed.error.text && (
        <details className="error-details step-details">
          <summary>Details</summary>
          <p className="mono">{failed.error.details}</p>
        </details>
      )}
      {!busy && (
        <div className="form-actions">
          {done && (
            <>
              <Button
                variant="primary"
                icon={ExternalLink}
                onClick={() => onOpen(flow.request.slug)}
              >
                Open {domain}
              </Button>
              <a className="btn btn-secondary btn-md" href={siteHref(flow.request.slug)}>
                Site details
              </a>
              <Button variant="ghost" onClick={onClose}>
                Done
              </Button>
            </>
          )}
          {failed && (
            <>
              <Button variant="primary" icon={RotateCw} onClick={onRetry}>
                Retry
              </Button>
              <Button variant="ghost" onClick={onClose}>
                Close
              </Button>
            </>
          )}
        </div>
      )}
    </Card>
  );
}

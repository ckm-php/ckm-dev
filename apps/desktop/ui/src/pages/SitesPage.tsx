import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, InstalledInfo, SiteInfo } from '../bridge';
import {
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  PageHeader,
  StepList,
  useToast,
} from '../components';
import { ChevronRight, ExternalLink, Folder, Globe, Plus, RotateCw } from '../components/icons';
import { siteHref } from '../nav';
import { siteLineText } from '../operation';
import {
  createFlow,
  failedStep,
  isDone,
  runFlow,
  stepHint,
  stepLabel,
  type FlowState,
} from '../state/addSiteFlow';
import { mapError, type MappedError } from '../state/errorMap';
import {
  defaultPhpLine,
  phpChoices,
  phpLineOf,
  slugFromFolder,
  slugProblem,
  type PhpChoice,
} from '../state/siteForm';
import { RepairCard } from './RepairCard';

interface SitesPageProps {
  bridge: Bridge;
  /** `#/sites?add`: open the form and put focus on Choose folder. */
  addRequested: boolean;
  /** Called after the Add site flow, which starts services, so the sidebar can catch up. */
  onServicesChanged: () => void;
}

/** The installed PHP lines, each once. */
function installedLines(installed: InstalledInfo[]): string[] {
  return [
    ...new Set(installed.filter((row) => row.name === 'php').map((row) => phpLineOf(row.version))),
  ];
}

/**
 * The sites this profile serves, each linking to its details, and the
 * one-click Add site: choose a folder, press Add, and the flow saves the
 * site, installs what it lacks, sets up hosts and HTTPS and starts the
 * services, ending on an Open button.
 */
export function SitesPage({ bridge, addRequested, onServicesChanged }: SitesPageProps) {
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
  const [flow, setFlow] = useState<FlowState | null>(null);
  const [flowBusy, setFlowBusy] = useState(false);
  const [reloadKey, setReloadKey] = useState(0);
  const flowRef = useRef(false);
  const requestRef = useRef(0);
  const chooseRef = useRef<HTMLButtonElement>(null);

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

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // `#/sites?add` opens the form (adjusted while rendering, not in an effect), then focus moves
  // to Choose folder.
  const [addSeen, setAddSeen] = useState(false);
  if (addRequested !== addSeen) {
    setAddSeen(addRequested);
    if (addRequested) setFormOpen(true);
  }
  useEffect(() => {
    if (addRequested) chooseRef.current?.focus();
  }, [addRequested]);

  const changeRoot = (value: string) => {
    setRoot(value);
    if (!slugEdited) setSlug(slugFromFolder(value));
  };

  // The native dialog only chooses; validation stays in `ck_core::site`.
  const chooseFolder = async () => {
    try {
      const picked = await bridge.pickFolder();
      if (picked !== null) changeRoot(picked);
    } catch (reason: unknown) {
      setError(mapError(reason));
    }
  };

  const resetForm = () => {
    setRoot('');
    setSlug('');
    setSlugEdited(false);
    setFrontController(false);
  };

  // Started from the click only (never an effect), and guarded, so one press adds one site.
  const runFrom = async (start: FlowState) => {
    if (flowRef.current) return;
    flowRef.current = true;
    setFlowBusy(true);
    setError(null);
    setFlow(start);
    try {
      setFlow(await runFlow(start, bridge, setFlow));
    } finally {
      flowRef.current = false;
      setFlowBusy(false);
      setReloadKey((key) => key + 1);
      onServicesChanged();
      await refresh();
    }
  };

  const submit = (starter: boolean) => {
    void runFrom(
      createFlow({ slug: slug.trim(), root: root.trim(), phpLine: line, frontController, starter }),
    );
  };

  const closeFlow = () => {
    setFlow(null);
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
  const showForm = flow === null && (formOpen ?? (sites !== null && sites.length === 0));

  return (
    <>
      <PageHeader
        title="Sites"
        subtitle="Each site answers at name.test, over HTTP and HTTPS."
        actions={
          !showForm &&
          flow === null && (
            <Button variant="primary" icon={Plus} onClick={() => setFormOpen(true)}>
              Add site
            </Button>
          )
        }
      />
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      {flow && (
        <FlowCard
          flow={flow}
          busy={flowBusy}
          onRetry={() => void runFrom(flow)}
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
                Project folder
                <span className="input-with-button">
                  <input
                    className="input"
                    value={root}
                    onChange={(event) => changeRoot(event.target.value)}
                    placeholder="/home/you/code/myapp"
                    autoComplete="off"
                    spellCheck={false}
                  />
                  <Button ref={chooseRef} icon={Folder} onClick={() => void chooseFolder()}>
                    Choose folder…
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
              <label className="field field-check field-wide">
                <input
                  type="checkbox"
                  checked={frontController}
                  onChange={(event) => setFrontController(event.target.checked)}
                />
                Route all requests to index.php (Laravel, Symfony)
              </label>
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
              Add installs what the site needs, sets up the hosts file and HTTPS (your password may
              be asked for once) and starts the services. Create starter site also makes the folder
              with a starter page.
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
                title={
                  <a className="row-link" href={siteHref(site.slug)}>
                    {site.domain}
                  </a>
                }
                subtitle={
                  <>
                    <span className="mono">{site.root}</span> · {siteLineText(site)}
                  </>
                }
                trailing={
                  <>
                    <Button
                      size="sm"
                      icon={ExternalLink}
                      aria-label={`Open ${site.domain}`}
                      onClick={() => void openSite(site.slug)}
                    >
                      Open
                    </Button>
                    <ChevronRight size={16} className="list-row-chevron" aria-hidden="true" />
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
          hint="Add a project folder and CK Dev serves it at name.test."
          action={
            <Button variant="primary" icon={Plus} onClick={() => setFormOpen(true)}>
              Add site
            </Button>
          }
        />
      )}

      <RepairCard bridge={bridge} title="Hosts file and HTTPS" reloadKey={reloadKey} />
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

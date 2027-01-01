import { useCallback, useEffect, useRef, useState } from 'react';
import {
  type ApplyFailure,
  type Bridge,
  type RewriteId,
  type RewritePreset,
  type SiteInfo,
  startSiteServices,
  type TrustInfo,
} from '../bridge';
import { nothingChanged } from '../bridge/errors';
import {
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  LogViewer,
  PageHeader,
  StatusPill,
  Switch,
  TabBar,
  TabPanel,
  Tabs,
  useConfirm,
  useToast,
} from '../components';
import {
  ChevronLeft,
  Code,
  Copy,
  ExternalLink,
  Folder,
  FolderOpen,
  Globe,
  Hexagon,
  Lock,
  Pause,
  Play,
  RotateCw,
  Terminal,
  Trash,
} from '../components/icons';
import { pageHref, phpSlot, siteHref, slotHref, useRoute, type SiteTab } from '../nav';
import { mapError, type MappedError } from '../state/errorMap';
import { siteLogId } from '../state/logView';
import { certificateText, trustDetails, trustLine } from '../state/repairText';
import { nodeMajorOf } from '../state/runtimeGroups';
import {
  chooseRewrite,
  editRewrite,
  folderProblemText,
  nodeChoices,
  parentSuggestion,
  phpLineOf,
  resetRewrite,
  rewriteDiffers,
  rewriteDraft,
  rewriteLabel,
  rewriteRequest,
  webDirProblem,
} from '../state/siteForm';
import { useLogFollow } from '../state/useLogFollow';
import type { StatusState } from '../state/useStatus';
import { RunningDirField } from './RunningDirField';
import { StartupTab } from './StartupTab';
import '../styles/topic.css';

interface SiteDetailsPageProps {
  bridge: Bridge;
  slug: string;
  /** The one status poller. */
  statusState: StatusState;
  /** So the sidebar can catch up. */
  onServicesChanged: () => void;
}

const TABS: { value: SiteTab; label: string }[] = [
  { value: 'overview', label: 'Overview' },
  { value: 'rewrite', label: 'URL rewrite' },
  { value: 'startup', label: 'Start-up' },
  { value: 'logs', label: 'Logs' },
];

/** Saves, then restarts so it is served. */
type SaveAndRestart = (save: () => Promise<unknown>, done: string) => void;

/** One site: header actions, then Overview, URL rewrite, Start-up and Logs tabs. */
export function SiteDetailsPage({
  bridge,
  slug,
  statusState,
  onServicesChanged,
}: SiteDetailsPageProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const route = useRoute();
  const tab = route.siteTab ?? 'overview';
  const [site, setSite] = useState<SiteInfo | null | undefined>(undefined);
  const [lines, setLines] = useState<string[]>([]);
  const [nodeMajors, setNodeMajors] = useState<string[]>([]);
  const [presets, setPresets] = useState<RewritePreset[]>([]);
  const [error, setError] = useState<MappedError | null>(null);
  // Only when a restart failed after a saved change.
  const [retry, setRetry] = useState<(() => void) | null>(null);
  const [down, setDown] = useState<{ failed: ApplyFailure[]; done: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    return Promise.all([bridge.sites(), bridge.installed()]).then(
      ([sites, installed]) => {
        if (requestRef.current !== request) return;
        setSite(sites.find((entry) => entry.slug === slug) ?? null);
        setLines(
          [
            ...new Set(
              installed.filter((row) => row.name === 'php').map((row) => phpLineOf(row.version)),
            ),
          ].sort(),
        );
        setNodeMajors(
          installed.filter((row) => row.name === 'node').map((row) => nodeMajorOf(row.version)),
        );
      },
      (reason: unknown) => {
        if (requestRef.current !== request) return;
        setError(mapError(reason));
        setRetry(null);
      },
    );
  }, [bridge, slug]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    let live = true;
    bridge.siteRewritePresets().then(
      (found) => {
        if (live) setPresets(found);
      },
      (reason: unknown) => {
        if (live) setError(mapError(reason));
      },
    );
    return () => {
      live = false;
    };
  }, [bridge]);

  const run = async (
    action: () => Promise<string | null>,
    retryFor?: () => (() => void) | null,
  ) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    setRetry(null);
    setDown(null);
    try {
      const text = await action();
      if (text) toast.show({ kind: 'success', text });
    } catch (reason: unknown) {
      setError(mapError(reason));
      setRetry(() => retryFor?.() ?? null);
    } finally {
      await refresh();
      busyRef.current = false;
      setBusy(false);
    }
  };

  if (site === undefined) {
    return <BackLink />;
  }
  if (site === null) {
    return (
      <>
        <BackLink />
        <EmptyState
          icon={Globe}
          title="This site is not in your list"
          hint={`No site is named ${slug}. It may have been removed.`}
          action={
            <a className="btn btn-secondary btn-md" href={pageHref('sites')}>
              Show all sites
            </a>
          }
        />
      </>
    );
  }

  const folderProblem = folderProblemText(site);

  const copyUrl = async () => {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(site.url);
      toast.show({ kind: 'success', text: `Copied ${site.url}` });
    } catch {
      toast.show({ kind: 'warning', text: `Could not copy. The address is ${site.url}` });
    }
  };

  // A saved change needs a restart; what serves this site starts too.
  const saveAndRestart: SaveAndRestart = (save, done) => {
    let saved = false;
    void run(
      async () => {
        await save();
        saved = true;
        const applied = await bridge.applyRestart();
        const failed = [...applied.failed];
        if (applied.restarted.length > 0) {
          const rest = applied.services.filter(({ id }) => !applied.restarted.includes(id));
          failed.push(...(await startSiteServices(bridge, slug, rest)));
        }
        return outcome(failed, done);
      },
      () => (saved ? () => retryRestart(done) : null),
    );
  };

  /** Null while the warning shows what stayed down. */
  const outcome = (failed: ApplyFailure[], done: string) => {
    onServicesChanged();
    if (failed.length === 0) return done;
    setDown({ failed, done });
    return null;
  };

  // A second Apply would remember only what runs now, so Retry restarts with the user's last set.
  const retryRestart = (done: string) =>
    void run(
      async () => {
        const { services } = await bridge.restartEngine();
        return outcome(await startSiteServices(bridge, slug, services), done);
      },
      () => () => retryRestart(done),
    );

  const remove = async () => {
    const ok = await confirm({
      title: `Remove ${site.domain}?`,
      message: `CK Dev stops serving it${
        site.startup ? ' and stops its start-up command' : ''
      }. If Nginx is running, it restarts briefly. The folder ${site.root} and its files are kept.`,
      confirmLabel: 'Remove site',
      destructive: true,
    });
    if (!ok) return;
    await run(async () => {
      const removed = await bridge.siteRemove(site.slug);
      window.location.hash = pageHref('sites');
      onServicesChanged();
      if (removed.apply_error !== null) {
        toast.show({
          kind: 'warning',
          text: `${site.domain} removed, but Nginx was not updated: ${removed.apply_error.message}`,
        });
      }
      if (removed.startup_error !== null) {
        toast.show({
          kind: 'warning',
          text: `${site.domain} removed, but its start-up command is still running until Stop all: ${removed.startup_error.message}`,
        });
      }
      return removed.apply_error === null && removed.startup_error === null
        ? `${site.domain} removed.`
        : null;
    });
  };

  const open = (action: () => Promise<void>) =>
    void run(async () => {
      await action();
      return null;
    });

  return (
    <>
      <BackLink />
      <PageHeader
        title={site.domain}
        subtitle={<span className="mono">{site.url}</span>}
        actions={
          <div className="site-actions">
            <Button
              variant="primary"
              icon={ExternalLink}
              disabled={busy}
              onClick={() =>
                void run(async () => `Opened ${await bridge.siteOpen(site.slug)} in your browser.`)
              }
            >
              Open
            </Button>
            <Button icon={Copy} onClick={() => void copyUrl()}>
              Copy URL
            </Button>
            <Button
              icon={FolderOpen}
              disabled={busy}
              onClick={() => open(() => bridge.siteOpenFolder(site.slug))}
            >
              Open folder
            </Button>
            <Button
              icon={Terminal}
              disabled={busy}
              onClick={() => open(() => bridge.siteOpenTerminal(site.slug))}
            >
              Open terminal
            </Button>
          </div>
        }
      />
      {error && (
        <ErrorBanner
          error={error}
          actions={
            retry && (
              <Button size="sm" icon={RotateCw} disabled={busy} onClick={retry}>
                Retry
              </Button>
            )
          }
          onDismiss={() => {
            setError(null);
            setRetry(null);
          }}
        />
      )}
      {down && (
        <Banner
          kind="warning"
          title="Saved, but not everything came back"
          actions={
            <Button
              size="sm"
              icon={RotateCw}
              disabled={busy}
              onClick={() => retryRestart(down.done)}
            >
              Retry
            </Button>
          }
          onDismiss={() => setDown(null)}
        >
          {down.failed.map(({ service, reason }) => (
            <div key={service}>
              {service}: {reason}
            </div>
          ))}
        </Banner>
      )}
      {folderProblem !== null && (
        <Banner kind="warning" title={folderProblem.label}>
          <span className="mono">{site.web_root}</span> {folderProblem.detail}
        </Banner>
      )}

      <TabBar
        tabs={TABS}
        value={tab}
        onChange={(next) => {
          window.location.hash = siteHref(site.slug, next);
        }}
        label={site.domain}
        idPrefix="site"
      />
      <TabPanel idPrefix="site" value={tab}>
        {tab === 'overview' && (
          <>
            <Card title="Site" aria-label="Site" flush>
              <ul className="list">
                <ListRow
                  icon={Code}
                  title="PHP version"
                  subtitle={
                    site.php_installed
                      ? `URL rewrite: ${rewriteLabel(site.rewrite.preset, presets)}`
                      : `PHP ${site.php_line} is not installed, so the site answers 503.`
                  }
                  trailing={
                    <select
                      className="input input-sm"
                      aria-label="PHP version"
                      value={lines.includes(site.php_line) ? site.php_line : ''}
                      disabled={busy}
                      onChange={(event) => {
                        const next = event.target.value;
                        saveAndRestart(
                          () => bridge.siteLine(site.slug, next),
                          `${site.domain} now runs PHP ${next}.`,
                        );
                      }}
                    >
                      {!lines.includes(site.php_line) && (
                        <option value="">PHP {site.php_line} (not installed)</option>
                      )}
                      {lines.map((option) => (
                        <option key={option} value={option}>
                          PHP {option}
                        </option>
                      ))}
                    </select>
                  }
                />
                <ListRow
                  icon={Hexagon}
                  title="Node version"
                  subtitle={
                    site.node !== null && !nodeMajors.includes(site.node)
                      ? `Node ${site.node} is not installed: install it on the Node page.`
                      : 'For node and npm in this folder. A .nvmrc or .node-version file there wins.'
                  }
                  trailing={
                    <select
                      className="input input-sm"
                      aria-label="Node version"
                      value={site.node ?? ''}
                      disabled={busy}
                      onChange={(event) => {
                        // No restart: nothing is served by Node.
                        const next = event.target.value;
                        void run(async () => {
                          await bridge.siteSetNode(site.slug, next || null);
                          return next
                            ? `${site.domain} now uses Node ${next}.`
                            : `${site.domain} has no Node version now.`;
                        });
                      }}
                    >
                      {nodeChoices(nodeMajors, site.node).map((choice) => (
                        <option key={choice.value} value={choice.value}>
                          {choice.label}
                        </option>
                      ))}
                    </select>
                  }
                />
              </ul>
            </Card>
            <DirectoriesSection
              key={`${site.root}\n${site.web_dir}`}
              bridge={bridge}
              site={site}
              busy={busy}
              onSave={saveAndRestart}
              onError={(reason) => setError(mapError(reason))}
            />
            <SslSection bridge={bridge} site={site} busy={busy} onSave={saveAndRestart} />
            <Card aria-label="Remove" flush>
              <ul className="list">
                <ListRow
                  title="Remove this site"
                  subtitle="CK Dev stops serving it. Its folder and files are kept."
                  trailing={
                    <Button
                      size="sm"
                      variant="danger"
                      icon={Trash}
                      disabled={busy}
                      onClick={() => void remove()}
                    >
                      Remove site
                    </Button>
                  }
                />
              </ul>
            </Card>
          </>
        )}
        {tab === 'rewrite' && (
          <RewriteTab
            key={site.slug}
            bridge={bridge}
            site={site}
            presets={presets}
            busy={busy}
            onRun={run}
            onServicesChanged={onServicesChanged}
          />
        )}
        {tab === 'startup' && (
          <StartupTab
            key={site.slug}
            bridge={bridge}
            site={site}
            statusState={statusState}
            busy={busy}
            onRun={run}
            onServicesChanged={onServicesChanged}
          />
        )}
        {tab === 'logs' && <LogsTab bridge={bridge} site={site} />}
      </TabPanel>
    </>
  );
}

interface DirectoriesSectionProps {
  bridge: Bridge;
  site: SiteInfo;
  busy: boolean;
  onSave: SaveAndRestart;
  onError: (reason: unknown) => void;
}

/** Remounted after each save, so the draft starts from the store. */
function DirectoriesSection({ bridge, site, busy, onSave, onError }: DirectoriesSectionProps) {
  const [root, setRoot] = useState(site.root);
  const [webDir, setWebDir] = useState(site.web_dir);
  // Null until a detect answers.
  const [subfolders, setSubfolders] = useState<string[] | null>(null);
  const detectRef = useRef(0);

  // Read only; an unreadable folder offers no subfolders.
  const detect = useCallback(
    (folder: string, preselect: boolean) => {
      const request = ++detectRef.current;
      bridge.siteDetect(folder).then(
        (found) => {
          if (detectRef.current !== request) return;
          setSubfolders(found.subfolders);
          if (preselect) setWebDir(found.web_dir ?? '');
        },
        () => {
          if (detectRef.current === request) setSubfolders([]);
        },
      );
    },
    [bridge],
  );

  useEffect(() => {
    detect(site.root, false);
  }, [detect, site.root]);

  const browse = async () => {
    try {
      const picked = await bridge.pickFolder();
      if (picked === null) return;
      setRoot(picked);
      setWebDir('');
      setSubfolders(null);
      detect(picked, true);
    } catch (reason: unknown) {
      onError(reason);
    }
  };

  const changed = root.trim() !== site.root || webDir !== site.web_dir;
  const valid = webDirProblem(webDir) === null;
  const suggestion = parentSuggestion(site.root, site.web_dir);
  const save = (nextRoot: string, nextWebDir: string) =>
    onSave(
      () => bridge.siteSetDirs(site.slug, nextRoot, nextWebDir),
      `${site.domain} now serves ${nextWebDir === '' ? nextRoot : `${nextRoot}, folder ${nextWebDir}`}.`,
    );

  return (
    <>
      {suggestion && (
        <Banner
          kind="info"
          title={`Use the parent folder as site directory and ${suggestion.webDir} as running directory`}
          actions={
            <Button
              size="sm"
              disabled={busy}
              onClick={() => save(suggestion.root, suggestion.webDir)}
            >
              Use it
            </Button>
          }
        >
          The site directory then holds the whole project, and Nginx serves only {suggestion.webDir}
          .
        </Banner>
      )}
      <Card title="Directories" aria-label="Directories">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (changed && valid && !busy) save(root.trim(), webDir);
          }}
        >
          <div className="form-grid">
            <label className="field field-wide">
              Site directory
              <span className="input-with-button">
                <input
                  className="input"
                  value={root}
                  onChange={(event) => {
                    setRoot(event.target.value);
                    setSubfolders(null);
                  }}
                  onBlur={() => {
                    if (root.trim() !== '') detect(root.trim(), false);
                  }}
                  autoComplete="off"
                  spellCheck={false}
                />
                <Button icon={Folder} disabled={busy} onClick={() => void browse()}>
                  Browse…
                </Button>
              </span>
              <span className="field-hint">
                The project folder; Open folder and Open terminal use it.
              </span>
            </label>
            <RunningDirField
              value={webDir}
              subfolders={subfolders}
              hint="The folder the site serves."
              onChange={setWebDir}
            />
          </div>
          <div className="form-actions">
            <Button type="submit" disabled={!changed || !valid || busy || root.trim() === ''}>
              Save
            </Button>
          </div>
          <p className="form-note">Save restarts the services for a few seconds.</p>
        </form>
      </Card>
    </>
  );
}

interface SslSectionProps {
  bridge: Bridge;
  site: SiteInfo;
  busy: boolean;
  onSave: SaveAndRestart;
}

function SslSection({ bridge, site, busy, onSave }: SslSectionProps) {
  const [trust, setTrust] = useState<TrustInfo | null>(null);

  // Slow (certutil per store), so loaded only here.
  useEffect(() => {
    let live = true;
    bridge.trustStatus().then(
      (found) => {
        if (live) setTrust(found);
      },
      (reason: unknown) => console.error('trust_status failed', reason),
    );
    return () => {
      live = false;
    };
  }, [bridge]);

  const trusted = trust?.status === 'current';

  return (
    <Card title="SSL" aria-label="SSL" className="list-wrap" flush>
      <ul className="list">
        <li className="list-row">
          <Switch
            label="HTTPS"
            description={
              site.https
                ? 'The site also answers over HTTPS with a local certificate.'
                : 'The site answers over HTTP only.'
            }
            checked={site.https}
            disabled={busy}
            onChange={(https) =>
              onSave(
                () => bridge.siteSetHttps(site.slug, https),
                https ? `HTTPS is on for ${site.domain}.` : `HTTPS is off for ${site.domain}.`,
              )
            }
          />
        </li>
        {site.https && (
          <>
            <ListRow
              icon={Lock}
              title="Certificate"
              subtitle={certificateText(site.certificate_expires)}
            />
            <ListRow
              icon={Lock}
              title={
                <>
                  Local CA{' '}
                  {trust && (
                    <StatusPill
                      status={trusted ? 'running' : 'starting'}
                      label={trusted ? 'Trusted' : 'Needs repair'}
                    />
                  )}
                </>
              }
              subtitle={
                <>
                  {trustLine(trust)}
                  {trust && (
                    <details className="error-details store-details">
                      <summary>Details</summary>
                      <ul>
                        {trustDetails(trust).map((line) => (
                          <li key={line}>{line}</li>
                        ))}
                      </ul>
                    </details>
                  )}
                </>
              }
              trailing={
                trust &&
                !trusted && (
                  <a className="btn btn-secondary btn-sm" href={pageHref('settings')}>
                    Open Settings
                  </a>
                )
              }
            />
          </>
        )}
      </ul>
    </Card>
  );
}

interface RewriteTabProps {
  bridge: Bridge;
  site: SiteInfo;
  presets: RewritePreset[];
  busy: boolean;
  /** The returned text is toasted. */
  onRun: (action: () => Promise<string | null>) => Promise<void>;
  onServicesChanged: () => void;
}

/** A save restarts only Nginx; a refusal keeps the draft with Nginx's error. */
function RewriteTab({ bridge, site, presets, busy, onRun, onServicesChanged }: RewriteTabProps) {
  const [draft, setDraft] = useState(() => rewriteDraft(site.rewrite));
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const changed = rewriteDiffers(draft, site.rewrite);

  const save = () =>
    void onRun(async () => {
      setSaving(true);
      setFailure(null);
      try {
        const { preset, rules } = rewriteRequest(draft);
        const saved = await bridge.siteSetRewrite(site.slug, preset, rules);
        setDraft(rewriteDraft(saved.site.rewrite));
        return saved.applied ? 'Saved' : 'Saved; applies at the next start';
      } catch (reason: unknown) {
        if (!nothingChanged(reason)) throw reason;
        setFailure(mapError(reason).details);
        return null;
      } finally {
        setSaving(false);
        onServicesChanged();
      }
    });

  return (
    <>
      {failure !== null && (
        <Banner kind="danger" title="Nothing was changed" onDismiss={() => setFailure(null)}>
          <div className="error-details">
            <p className="mono">{failure}</p>
          </div>
        </Banner>
      )}
      <Card title="URL rewrite" aria-label="URL rewrite">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (changed && !busy) save();
          }}
        >
          <div className="form-grid">
            <label className="field field-wide">
              Preset
              <select
                className="input"
                value={draft.preset}
                disabled={busy}
                onChange={(event) =>
                  setDraft(
                    chooseRewrite(draft, event.target.value as RewriteId, presets, site.rewrite),
                  )
                }
              >
                {presets.map((preset) => (
                  <option key={preset.id} value={preset.id}>
                    {preset.label}
                  </option>
                ))}
                <option value="custom">{rewriteLabel('custom', presets)}</option>
              </select>
            </label>
            <label className="field field-wide">
              Rules
              <textarea
                className="input settings-directives"
                rows={10}
                value={draft.rules}
                disabled={busy}
                onChange={(event) => setDraft(editRewrite(draft, event.target.value))}
                autoComplete="off"
                spellCheck={false}
              />
            </label>
          </div>
          <div className="form-actions">
            <Button type="submit" variant="primary" loading={saving} disabled={!changed || busy}>
              Save
            </Button>
            <Button
              disabled={busy || !rewriteDiffers(draft, draft.base)}
              onClick={() => setDraft(resetRewrite(draft))}
            >
              Reset
            </Button>
          </div>
          <p className="form-note">
            {
              "These rules go inside this site's Nginx server block. Custom rules are your own Nginx config: they can serve any file in the site folder, including .env."
            }
          </p>
        </form>
      </Card>
    </>
  );
}

type SiteLog = 'access' | 'error';

const SITE_LOGS: { value: SiteLog; label: string }[] = [
  { value: 'access', label: 'Requests' },
  { value: 'error', label: 'Errors' },
];

function LogsTab({ bridge, site }: { bridge: Bridge; site: SiteInfo }) {
  const [which, setWhich] = useState<SiteLog>('access');
  const { view, loading, error, clearError, following, setFollowing } = useLogFollow(
    bridge,
    siteLogId(site.slug, which),
  );

  return (
    <div className="site-logs">
      {error && <ErrorBanner error={error} onDismiss={clearError} />}
      <div className="log-toolbar">
        <Tabs label="Log" options={SITE_LOGS} value={which} onChange={setWhich} />
        <Button
          size="sm"
          icon={following ? Pause : Play}
          aria-pressed={following}
          onClick={() => setFollowing(!following)}
        >
          {following ? 'Pause' : 'Follow'}
        </Button>
        {site.php_installed && (
          <a className="btn btn-ghost btn-sm" href={slotHref(phpSlot(site.php_line), 'logs')}>
            PHP {site.php_line} log
          </a>
        )}
      </div>
      <LogViewer
        lines={view?.lines ?? []}
        loading={loading}
        follow={following}
        label={`${site.domain} ${which === 'access' ? 'requests' : 'errors'}`}
        emptyText={which === 'access' ? 'No requests yet.' : 'No errors.'}
      />
    </div>
  );
}

function BackLink() {
  return (
    <a className="back-link" href={pageHref('sites')}>
      <ChevronLeft size={16} aria-hidden="true" />
      Sites
    </a>
  );
}

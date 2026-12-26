import { useState } from 'react';
import type { Bridge, CatalogRow, StatusInfo } from '../../bridge';
import { canStart, canStop } from '../../bridge/errors';
import {
  Button,
  ErrorBanner,
  LogViewer,
  Modal,
  StatusPill,
  TabBar,
  TabPanel,
  useConfirm,
  useToast,
} from '../../components';
import { Copy, ExternalLink, Pause, Play, RotateCw, Square, Trash } from '../../components/icons';
import { runtimeTabs, type RuntimeTab } from '../../nav';
import { mapError, type MappedError } from '../../state/errorMap';
import { COMPOSER_EXAMPLE, connectionLines, type RuntimeSlot } from '../../state/runtimeGroups';
import { servicePill } from '../../state/serviceStatus';
import { useLogFollow } from '../../state/useLogFollow';
import type { StatusState } from '../../state/useStatus';
import { phpLineOf } from '../../state/siteForm';
import { buildText, versionText } from '../../state/versionText';
import { ConfigTab } from './ConfigTab';
import { PhpSettingsTab } from './PhpTabs';
import { ServiceSettingsTab } from './ServiceSettingsTab';

const TAB_LABELS: Record<RuntimeTab, string> = {
  service: 'Service',
  settings: 'Settings',
  fpm: 'FPM',
  extensions: 'Extensions',
  config: 'Config',
  logs: 'Logs',
  about: 'About',
};

interface RuntimeDialogProps {
  bridge: Bridge;
  /** An installed slot. */
  slot: RuntimeSlot;
  tab: RuntimeTab;
  onTab: (tab: RuntimeTab) => void;
  onClose: () => void;
  status: StatusInfo | null;
  /** The status poller's `run`: service actions pause the poll, then refresh. */
  run: StatusState['run'];
  /** A service action or a runtime action (install, update, uninstall) is running. */
  busy: boolean;
  /** Asks, then uninstalls `row`; the page owns the confirm and the progress. */
  onUninstall: (row: CatalogRow) => void;
  /** phpMyAdmin is installed, so MySQL's Service tab offers to open it. */
  phpMyAdmin: boolean;
}

/** One runtime's dialog: its service, settings, generated config, log and what is installed. */
export function RuntimeDialog({
  bridge,
  slot,
  tab,
  onTab,
  onClose,
  status,
  run,
  busy,
  onUninstall,
  phpMyAdmin,
}: RuntimeDialogProps) {
  const idPrefix = `runtime-${slot.slot}`;
  const tabs = runtimeTabs(slot.slot);
  // A tab this runtime does not have (FPM on Nginx) shows the first one.
  const current = tabs.includes(tab) ? tab : tabs[0];
  const line = slot.name === 'php' && slot.current ? phpLineOf(slot.current.version) : null;
  return (
    <Modal open size="lg" title={slot.title} subtitle={slot.description} onClose={onClose}>
      <TabBar
        tabs={tabs.map((value) => ({ value, label: TAB_LABELS[value] }))}
        value={current}
        onChange={onTab}
        label={slot.title}
        idPrefix={idPrefix}
      />
      <TabPanel idPrefix={idPrefix} value={current}>
        {line !== null &&
          (current === 'settings' || current === 'fpm' || current === 'extensions') && (
            <PhpSettingsTab
              key={current}
              bridge={bridge}
              line={line}
              tab={current}
              run={run}
              busy={busy}
            />
          )}
        {current === 'settings' && (slot.name === 'nginx' || slot.name === 'mysql') && (
          <ServiceSettingsTab bridge={bridge} name={slot.name} run={run} busy={busy} />
        )}
        {current === 'config' && <ConfigTab bridge={bridge} name={slot.name} line={line} />}
        {current === 'service' && (
          <ServiceTab
            bridge={bridge}
            slot={slot}
            status={status}
            run={run}
            busy={busy}
            phpMyAdmin={phpMyAdmin}
          />
        )}
        {current === 'logs' && (
          <ServiceLog key={slot.slot} bridge={bridge} id={`service:${slot.slot}`} />
        )}
        {current === 'about' && (
          <AboutTab bridge={bridge} slot={slot} run={run} busy={busy} onUninstall={onUninstall} />
        )}
      </TabPanel>
    </Modal>
  );
}

function ServiceTab({
  bridge,
  slot,
  status,
  run,
  busy,
  phpMyAdmin,
}: Pick<RuntimeDialogProps, 'bridge' | 'slot' | 'status' | 'run' | 'busy' | 'phpMyAdmin'>) {
  const toast = useToast();
  const confirm = useConfirm();
  const [error, setError] = useState<MappedError | null>(null);
  const id = slot.slot;
  const service = status?.services.find((item) => item.id === id) ?? null;
  // With the engine off there is no service entry; Start brings the engine up first.
  const state = service?.state ?? 'stopped';
  const lines = connectionLines(slot.name);

  const act = (action: () => Promise<unknown>, success: string) => {
    setError(null);
    run(action).then(
      () => toast.show({ kind: 'success', text: success }),
      (reason: unknown) => setError(mapError(reason)),
    );
  };

  const stop = async () => {
    const ok = await confirm({
      title: `Stop ${slot.title}?`,
      message: 'Sites that use it stop answering until it starts again.',
      confirmLabel: 'Stop',
      destructive: true,
    });
    if (ok) act(() => bridge.stopService(id), `${slot.title} stopped.`);
  };

  return (
    <>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      <dl className="runtime-facts">
        <dt>State</dt>
        <dd>
          {status === null ? (
            <StatusPill status="unknown" />
          ) : (
            <StatusPill {...servicePill(service)} />
          )}
        </dd>
        <dt>PID</dt>
        <dd>{service?.pid ?? '—'}</dd>
        <dt>Port</dt>
        <dd>{service?.port ?? '—'}</dd>
      </dl>
      <div className="runtime-actions">
        {canStop(state) ? (
          <Button icon={Square} disabled={busy} onClick={() => void stop()}>
            Stop
          </Button>
        ) : (
          <Button
            variant="primary"
            icon={Play}
            disabled={busy || !canStart(state)}
            onClick={() => act(() => bridge.startService(id), `${slot.title} started.`)}
          >
            Start
          </Button>
        )}
        <Button
          icon={RotateCw}
          disabled={busy || state !== 'running'}
          onClick={() => act(() => bridge.restartService(id), `${slot.title} restarted.`)}
        >
          Restart
        </Button>
        {slot.name === 'mailpit' && (
          <Button
            icon={ExternalLink}
            disabled={state !== 'running'}
            onClick={() => {
              setError(null);
              bridge.openMailInbox().catch((reason: unknown) => setError(mapError(reason)));
            }}
          >
            Open inbox
          </Button>
        )}
        {slot.name === 'mysql' && phpMyAdmin && (
          <Button
            icon={ExternalLink}
            disabled={busy}
            onClick={() =>
              act(() => bridge.openPhpMyAdmin(), 'phpMyAdmin is open in your browser.')
            }
          >
            Open phpMyAdmin
          </Button>
        )}
      </div>
      {lines.length > 0 && (
        <CopyLines
          lines={lines}
          caption="For your app’s .env"
          label="Connection lines, read-only"
          copied="Copied the connection lines."
        />
      )}
    </>
  );
}

interface CopyLinesProps {
  lines: readonly string[];
  /** What the lines are for, above them. */
  caption: string;
  /** The read-only block's accessible name. */
  label: string;
  /** The toast after a copy. */
  copied: string;
}

/** Read-only lines with one Copy for all of them. */
function CopyLines({ lines, caption, label, copied }: CopyLinesProps) {
  const toast = useToast();
  const text = lines.join('\n');
  const copy = async () => {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(`${text}\n`);
      toast.show({ kind: 'success', text: copied });
    } catch {
      toast.show({
        kind: 'warning',
        text: 'Could not copy. Select the lines and copy them instead.',
      });
    }
  };
  return (
    <>
      <div className="config-toolbar">
        <span className="config-picker">{caption}</span>
        <Button size="sm" icon={Copy} onClick={() => void copy()}>
          Copy
        </Button>
      </div>
      <pre className="config-text" tabIndex={0} aria-label={label}>
        {text}
      </pre>
    </>
  );
}

/** The service's log with Follow; mounted only while its tab shows, so nothing polls behind. */
function ServiceLog({ bridge, id }: { bridge: Bridge; id: string }) {
  const { view, error, clearError, following, setFollowing } = useLogFollow(bridge, id);
  return (
    <>
      {error && <ErrorBanner error={error} onDismiss={clearError} />}
      <div className="log-toolbar">
        <Button
          size="sm"
          icon={following ? Pause : Play}
          aria-pressed={following}
          onClick={() => setFollowing(!following)}
        >
          {following ? 'Pause' : 'Follow'}
        </Button>
      </div>
      <LogViewer
        lines={view?.lines ?? []}
        loading={view === null && error === null}
        follow={following}
        label={`${id} log lines`}
        emptyText="Nothing logged yet."
      />
    </>
  );
}

function AboutTab({
  bridge,
  slot,
  run,
  busy,
  onUninstall,
}: Pick<RuntimeDialogProps, 'bridge' | 'slot' | 'run' | 'busy' | 'onUninstall'>) {
  const toast = useToast();
  const [error, setError] = useState<MappedError | null>(null);
  const current = slot.current;
  if (!current) return null;
  // It starts MySQL, PHP and Nginx when they are stopped, so it runs as a service action.
  const openPhpMyAdmin = () => {
    setError(null);
    run(() => bridge.openPhpMyAdmin()).then(
      () => toast.show({ kind: 'success', text: 'phpMyAdmin is open in your browser.' }),
      (reason: unknown) => setError(mapError(reason)),
    );
  };
  return (
    <>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      <dl className="runtime-facts">
        <dt>Version</dt>
        <dd>{versionText(current.version)}</dd>
        <dt>Build</dt>
        <dd>{current.build ?? '—'}</dd>
        <dt>Licence</dt>
        <dd>{current.license}</dd>
      </dl>
      {slot.name === 'composer' && (
        <>
          <p className="muted">
            Run it in a project folder. It uses that project’s PHP line: its .php-version file, else
            the site that holds the folder, else the newest PHP installed.
          </p>
          <CopyLines
            lines={[COMPOSER_EXAMPLE]}
            caption="In a terminal"
            label="Composer command, read-only"
            copied="Copied the command."
          />
        </>
      )}
      <div className="runtime-actions">
        {slot.name === 'phpmyadmin' && (
          <Button variant="primary" icon={ExternalLink} disabled={busy} onClick={openPhpMyAdmin}>
            Open phpMyAdmin
          </Button>
        )}
        <Button variant="danger" icon={Trash} disabled={busy} onClick={() => onUninstall(current)}>
          Uninstall
        </Button>
      </div>
      {slot.leftovers.length > 0 && (
        <section aria-label="Older versions on disk">
          <h3 className="runtime-section-title">Older versions on disk</h3>
          <ul className="runtime-leftovers">
            {slot.leftovers.map((row) => (
              <li key={row.version}>
                <span>{buildText(row)}</span>
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Trash}
                  disabled={busy}
                  onClick={() => onUninstall(row)}
                >
                  Uninstall
                </Button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </>
  );
}

import { useState, type ReactNode } from 'react';
import type { Bridge, CatalogRow, StatusInfo } from '../../bridge';
import { canStart, canStop } from '../../bridge/errors';
import {
  Button,
  CopyLines,
  ErrorBanner,
  LogViewer,
  Modal,
  StatusPill,
  TabBar,
  TabPanel,
  useConfirm,
  useToast,
} from '../../components';
import { ExternalLink, Pause, Play, RotateCw, Square, Trash } from '../../components/icons';
import { defaultRuntimeTab, runtimeTabs, type RuntimeTab } from '../../nav';
import { mapError, type MappedError } from '../../state/errorMap';
import { COMPOSER_EXAMPLE, isSiteService, type RuntimeSlot } from '../../state/runtimeGroups';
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
  password: 'Password',
  fpm: 'FPM',
  extensions: 'Extensions',
  config: 'Config',
  logs: 'Logs',
  about: 'About',
};

interface RuntimeViewProps {
  bridge: Bridge;
  /** An installed slot. */
  slot: RuntimeSlot;
  status: StatusInfo | null;
  /** The status poller's `run`: service actions pause the poll, then refresh. */
  run: StatusState['run'];
  /** A service action or a runtime action (install, update, uninstall) is running. */
  busy: boolean;
  /** Asks, then uninstalls `row`; the page owns the confirm and the progress. */
  onUninstall: (row: CatalogRow) => void;
}

export interface RuntimePanelProps extends RuntimeViewProps {
  /** The tabs to show, in order: `runtimeTabs` in the dialog, `PHP_TABS` or `DATABASE_TABS` inline. */
  tabs: readonly RuntimeTab[];
  /** The tab to show; null, or one not in `tabs`, shows the first. */
  tab: RuntimeTab | null;
  onTab: (tab: RuntimeTab) => void;
  /** The Settings tab of a slot whose form the page owns (PostgreSQL's password). */
  settings?: ReactNode;
  /** The Password tab, owned by the page too (MySQL's). */
  password?: ReactNode;
}

/**
 * One runtime's tabs without a dialog around them: its service, settings, generated config, log
 * and what is installed. The PHP and Database pages show it inline; the Runtimes dialog wraps it.
 */
export function RuntimePanel({
  bridge,
  slot,
  tabs,
  tab,
  onTab,
  status,
  run,
  busy,
  onUninstall,
  settings,
  password,
}: RuntimePanelProps) {
  const idPrefix = `runtime-${slot.slot}`;
  const current = tab !== null && tabs.includes(tab) ? tab : tabs[0];
  const line = slot.name === 'php' && slot.current ? phpLineOf(slot.current.version) : null;
  return (
    <>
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
        {current === 'settings' && settings}
        {current === 'password' && password}
        {current === 'config' && <ConfigTab bridge={bridge} name={slot.name} line={line} />}
        {current === 'service' && (
          <ServiceTab bridge={bridge} slot={slot} status={status} run={run} busy={busy} />
        )}
        {current === 'logs' && (
          <ServiceLog key={slot.slot} bridge={bridge} id={`service:${slot.slot}`} />
        )}
        {current === 'about' && (
          <AboutTab bridge={bridge} slot={slot} run={run} busy={busy} onUninstall={onUninstall} />
        )}
      </TabPanel>
    </>
  );
}

interface RuntimeDialogProps extends RuntimeViewProps {
  /** The route's tab; null opens Settings when the slot has one, else its first tab. */
  tab: RuntimeTab | null;
  onTab: (tab: RuntimeTab) => void;
  onClose: () => void;
}

/** The Runtimes page's dialog for a slot without a page of its own (Nginx, Composer). */
export function RuntimeDialog({ tab, onClose, ...view }: RuntimeDialogProps) {
  const { slot } = view;
  return (
    <Modal open size="lg" title={slot.title} subtitle={slot.description} onClose={onClose}>
      <RuntimePanel
        {...view}
        tabs={runtimeTabs(slot.slot)}
        tab={tab ?? defaultRuntimeTab(slot.slot)}
      />
    </Modal>
  );
}

/** A slot's service state as a pill; nothing for a tool row or an empty slot. */
export function SlotStatusPill({ slot, status }: { slot: RuntimeSlot; status: StatusInfo | null }) {
  if (!slot.current || slot.kind === 'tool') return null;
  if (status === null) return <StatusPill status="unknown" />;
  return <StatusPill {...servicePill(status.services.find((item) => item.id === slot.slot))} />;
}

/**
 * A service's state as a dot after its name in a list; an unknown state says nothing to a screen
 * reader.
 */
export function SlotStateDot({ slot, status }: { slot: string; status: StatusInfo | null }) {
  const pill =
    status === null
      ? { status: 'unknown' as const }
      : servicePill(status.services.find((item) => item.id === slot));
  return (
    <span className={`slot-dot status-${pill.status}`}>
      <span className="status-dot" aria-hidden="true" />
      {pill.status !== 'unknown' && (
        <span className="visually-hidden">, {pill.label ?? pill.status}</span>
      )}
    </span>
  );
}

type ServiceProps = Pick<RuntimeViewProps, 'bridge' | 'slot' | 'status' | 'run' | 'busy'>;

function ServiceTab(props: ServiceProps) {
  return (
    <>
      <ServiceFacts slot={props.slot} status={props.status} />
      <ServiceControls {...props} />
    </>
  );
}

/** The service's state, PID and port. A site's start-up command may listen on none. */
export function ServiceFacts({
  slot,
  status,
}: {
  slot: Pick<RuntimeSlot, 'slot'>;
  status: StatusInfo | null;
}) {
  const service = status?.services.find((item) => item.id === slot.slot) ?? null;
  return (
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
      <dd>{service?.port || (service && isSiteService(service.id) ? 'no port' : '—')}</dd>
    </dl>
  );
}

interface ServiceControlsProps extends Omit<ServiceProps, 'slot'> {
  slot: Pick<RuntimeSlot, 'slot' | 'title'>;
  /** The page's own buttons after Restart, such as Open inbox or Open phpMyAdmin. */
  extra?: ReactNode;
  /** What Stop's confirmation says stops working. */
  stopMessage?: string;
}

/** Start or Stop, Restart and the page's `extra` buttons, with any failure above them. Stop asks first. */
export function ServiceControls({
  bridge,
  slot,
  status,
  run,
  busy,
  extra,
  stopMessage = 'Sites that use it stop answering until it starts again.',
}: ServiceControlsProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const [error, setError] = useState<MappedError | null>(null);
  const id = slot.slot;
  const service = status?.services.find((item) => item.id === id) ?? null;
  // With the engine off there is no service entry; Start brings the engine up first.
  const state = service?.state ?? 'stopped';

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
      message: stopMessage,
      confirmLabel: 'Stop',
      destructive: true,
    });
    if (ok) act(() => bridge.stopService(id), `${slot.title} stopped.`);
  };

  return (
    <>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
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
        {extra}
      </div>
    </>
  );
}

/** The service's log with Follow; mounted only while its tab shows, so nothing polls behind. */
export function ServiceLog({ bridge, id }: { bridge: Bridge; id: string }) {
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

/** The installed version, its licence, Uninstall and any older versions left on disk. */
export function AboutTab({
  bridge,
  slot,
  run,
  busy,
  onUninstall,
}: Pick<RuntimeViewProps, 'bridge' | 'slot' | 'run' | 'busy' | 'onUninstall'>) {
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

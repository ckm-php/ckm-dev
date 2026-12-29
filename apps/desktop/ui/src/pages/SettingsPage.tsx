import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  Bridge,
  PortInfo,
  Settings as StoredSettings,
  SettingsInfo,
  StatusInfo,
  TerminalChoices,
  Theme,
} from '../bridge';
import {
  Button,
  Card,
  ErrorBanner,
  ListRow,
  LogViewer,
  PageHeader,
  StatusPill,
  Switch,
  Tabs,
  useToast,
  type Status,
} from '../components';
import { FolderOpen, Pause, Play, Plug, RefreshCw, RotateCw, Server } from '../components/icons';
import { mapError, type MappedError } from '../state/errorMap';
import { restartLines } from '../state/repairText';
import { applyTheme } from '../state/theme';
import { useLogFollow } from '../state/useLogFollow';
import type { StatusState } from '../state/useStatus';
import { RepairCard } from './RepairCard';
import { TerminalCommandsSwitch } from './TerminalCommandsSwitch';

export interface SettingsPageProps {
  bridge: Bridge;
  /** The engine's status, for the ports held by CK Dev. */
  status: StatusInfo | null;
  /** Runs an engine action with the status polling paused, then refreshes. */
  run: StatusState['run'];
  busy: boolean;
}

const THEMES: { value: Theme; label: string }[] = [
  { value: 'system', label: 'System' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
];

const PORT_PILL: Record<PortInfo['state'], { status: Status; label: string }> = {
  free: { status: 'running', label: 'Free' },
  ck: { status: 'running', label: 'CK Dev' },
  other: { status: 'failed', label: 'In use' },
  unknown: { status: 'unknown', label: 'Unknown' },
};

function portLine(port: PortInfo): string {
  switch (port.state) {
    case 'free':
      return 'Nothing else listens here.';
    case 'ck':
      return `Used by CK Dev's ${port.service ?? 'engine'}.`;
    case 'other':
      return `Held by ${port.holder ?? 'another program'}. CK Dev cannot use it until that program stops; the port is never changed for you.`;
    case 'unknown':
      return 'Could not be checked.';
  }
}

/**
 * General (start at login, bring services back at login, close to tray and the theme), the command
 * line (terminal and the commands by their own names), the ports,
 * the data folder, the engine with its log, and the hosts file and local CA (System integration).
 */
export function SettingsPage({ bridge, status, run, busy }: SettingsPageProps) {
  const toast = useToast();
  const [info, setInfo] = useState<SettingsInfo | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [saving, setSaving] = useState(false);
  const [ports, setPorts] = useState<PortInfo[] | null>(null);
  const [dataFolder, setDataFolder] = useState<string | null>(null);
  const [terminals, setTerminals] = useState<TerminalChoices | null>(null);
  const portsRequest = useRef(0);

  const fail = useCallback(
    (reason: unknown) => toast.show({ kind: 'danger', text: mapError(reason).text }),
    [toast],
  );

  useEffect(() => {
    let active = true;
    bridge.settings().then(
      (next) => active && setInfo(next),
      (reason: unknown) => active && setError(mapError(reason)),
    );
    bridge.paths().then(
      (next) => active && setDataFolder(next.data),
      (reason: unknown) => console.error('paths failed', reason),
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  // The command line settings exist where start at login does (Linux only so far, D26).
  const commandLine = info?.start_at_login_supported ?? false;
  useEffect(() => {
    if (!commandLine) return;
    let active = true;
    bridge.terminalChoices().then(
      (next) => active && setTerminals(next),
      (reason: unknown) => active && setError(mapError(reason)),
    );
    return () => {
      active = false;
    };
  }, [bridge, commandLine]);

  const checkPorts = useCallback(() => {
    const request = ++portsRequest.current;
    bridge.checkPorts().then(
      (next) => portsRequest.current === request && setPorts(next),
      (reason: unknown) => portsRequest.current === request && fail(reason),
    );
  }, [bridge, fail]);
  // Each status poll is a new object; only a service starting or stopping changes who holds a
  // port, so the check follows the services' states, not every poll.
  const servicesKey =
    status?.services.map((service) => `${service.id}:${service.state}`).join(',') ?? '';
  useEffect(() => {
    checkPorts();
  }, [checkPorts, servicesKey]);

  const save = (next: StoredSettings) => {
    setSaving(true);
    bridge
      .saveSettings(next)
      .then((stored) => {
        setInfo((current) => current && { ...current, settings: stored });
        applyTheme(stored.theme);
      }, fail)
      .finally(() => setSaving(false));
  };

  const setStartAtLogin = (enabled: boolean) => {
    setSaving(true);
    bridge
      .setStartAtLogin(enabled)
      .then((now) => setInfo((current) => current && { ...current, start_at_login: now }), fail)
      .finally(() => setSaving(false));
  };

  const openFolder = () => {
    bridge.openDataFolder().catch(fail);
  };

  const chooseTerminal = (id: string) => {
    setSaving(true);
    bridge
      .setTerminal(id)
      .then(async (next) => {
        setTerminals(next);
        // The settings hold the choice too: read them again, so a later save keeps it.
        setInfo(await bridge.settings());
      })
      .catch(fail)
      .finally(() => setSaving(false));
  };

  const stored = info?.settings;
  const supported = info?.start_at_login_supported ?? false;

  return (
    <>
      <PageHeader title="Settings" />
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      <Card title="General" aria-label="General">
        <div className="settings-switches">
          <Switch
            label="Start at login"
            description={
              supported
                ? 'CK Dev opens in the tray when you log in.'
                : 'Available on Linux only for now.'
            }
            checked={info?.start_at_login ?? false}
            disabled={!info || !supported || saving}
            onChange={setStartAtLogin}
          />
          <Switch
            label="Bring services back at login"
            description="A start at login starts the services you left running."
            checked={stored?.restore_at_login ?? true}
            disabled={!stored || saving}
            onChange={(on) => stored && save({ ...stored, restore_at_login: on })}
          />
          <Switch
            label="Close to tray"
            description={
              info && !info.tray
                ? 'Your desktop shows no tray icon, so closing the window closes CK Dev. Your services keep running either way.'
                : 'Closing the window keeps CK Dev in the tray. Your services keep running either way.'
            }
            checked={stored?.close_to_tray ?? true}
            disabled={!stored || saving}
            onChange={(on) => stored && save({ ...stored, close_to_tray: on })}
          />
          <div className="settings-choice">
            <span className="settings-choice-label">Theme</span>
            <Tabs
              label="Theme"
              options={THEMES}
              value={stored?.theme ?? 'system'}
              onChange={(theme) => stored && !saving && save({ ...stored, theme })}
            />
          </div>
        </div>
      </Card>

      {commandLine && (
        <Card title="Command line" aria-label="Command line">
          <div className="settings-switches">
            <label className="settings-choice">
              <span className="settings-choice-label">Terminal</span>
              <select
                className="input"
                value={terminals?.selected ?? 'system'}
                disabled={!terminals || saving}
                onChange={(event) => chooseTerminal(event.target.value)}
              >
                {terminals && !terminals.choices.some((c) => c.id === terminals.selected) && (
                  <option value={terminals.selected}>{terminals.selected} (not found)</option>
                )}
                {terminals?.choices.map((choice) => (
                  <option key={choice.id} value={choice.id}>
                    {choice.label}
                  </option>
                ))}
              </select>
            </label>
            <TerminalCommandsSwitch bridge={bridge} />
          </div>
        </Card>
      )}

      <Card
        title="Ports"
        aria-label="Ports"
        className="list-wrap"
        flush
        actions={
          <Button size="sm" variant="ghost" icon={RefreshCw} onClick={checkPorts}>
            Check again
          </Button>
        }
      >
        <ul className="list">
          {ports === null ? (
            <ListRow icon={Plug} title="Checking…" />
          ) : (
            ports.map((port) => (
              <ListRow
                key={port.label}
                icon={Plug}
                title={
                  <>
                    {port.label} <span className="mono">{port.port}</span>{' '}
                    <StatusPill {...PORT_PILL[port.state]} />
                  </>
                }
                subtitle={supported ? portLine(port) : 'Checked on Linux only for now.'}
              />
            ))
          )}
        </ul>
      </Card>

      <Card title="Data" aria-label="Data" className="list-wrap" flush>
        <ul className="list">
          <ListRow
            icon={FolderOpen}
            title="Data folder"
            subtitle={<span className="mono settings-path">{dataFolder ?? 'Loading…'}</span>}
            trailing={
              <Button size="sm" icon={FolderOpen} onClick={openFolder}>
                Open
              </Button>
            }
          />
        </ul>
      </Card>

      <EngineCard bridge={bridge} status={status} run={run} busy={busy} />

      <RepairCard bridge={bridge} />
    </>
  );
}

interface EngineCardProps {
  bridge: Bridge;
  status: StatusInfo | null;
  run: StatusState['run'];
  busy: boolean;
}

/**
 * The engine: its state, Restart everything (`ck apply`: back come exactly the services that
 * were running) and its log, read only while Show log is open.
 */
function EngineCard({ bridge, status, run, busy }: EngineCardProps) {
  const toast = useToast();
  // Retry restarts the engine with the services the user last left running: a second Apply
  // would remember only what runs now.
  const [failure, setFailure] = useState<MappedError | null>(null);
  const [logOpen, setLogOpen] = useState(false);

  const retryRestart = () => {
    setFailure(null);
    run(() => bridge.restartEngine()).then(
      () => toast.show({ kind: 'success', text: 'Engine restarted.' }),
      (reason: unknown) => setFailure(mapError(reason)),
    );
  };

  const restartAll = () => {
    setFailure(null);
    let lines: string[] = [];
    run(async () => {
      lines = restartLines(await bridge.applyRestart());
    }).then(
      () => {
        const [headline, ...failed] = lines;
        if (headline) toast.show({ kind: 'success', text: headline });
        if (failed.length > 0) setFailure({ text: failed.join('; '), details: failed.join('\n') });
      },
      (reason: unknown) => setFailure(mapError(reason)),
    );
  };

  const engine = status?.supervisor;

  return (
    <Card title="Engine" aria-label="Engine" className="list-wrap" flush>
      {failure && (
        <div className="card-banner">
          <ErrorBanner
            error={failure}
            actions={
              <Button size="sm" icon={RotateCw} disabled={busy} onClick={retryRestart}>
                Retry
              </Button>
            }
            onDismiss={() => setFailure(null)}
          />
        </div>
      )}
      <ul className="list">
        <ListRow
          icon={Server}
          title={
            <>
              CK Dev engine{' '}
              {status !== null && <StatusPill status={engine ? 'running' : 'stopped'} />}
            </>
          }
          subtitle="Runs your services in the background; closing the window keeps it running."
          trailing={
            <>
              <Button size="sm" variant="ghost" onClick={() => setLogOpen((open) => !open)}>
                {logOpen ? 'Hide log' : 'Show log'}
              </Button>
              <Button size="sm" icon={RotateCw} disabled={busy} onClick={restartAll}>
                Restart everything
              </Button>
            </>
          }
        />
      </ul>
      {logOpen && <EngineLog bridge={bridge} />}
    </Card>
  );
}

/** The engine's log with Follow; mounted only while shown, so it reads nothing otherwise. */
function EngineLog({ bridge }: { bridge: Bridge }) {
  const { view, loading, error, clearError, following, setFollowing } = useLogFollow(
    bridge,
    'engine',
  );
  return (
    <div className="engine-log">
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
        loading={loading}
        follow={following}
        label="Engine log lines"
      />
    </div>
  );
}

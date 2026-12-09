import { useCallback, useEffect, useRef, useState } from 'react';
import type {
  Bridge,
  PortInfo,
  Settings as StoredSettings,
  SettingsInfo,
  StatusInfo,
  Theme,
  TrustInfo,
  UninstallResult,
} from '../bridge';
import {
  Banner,
  Button,
  Card,
  ErrorBanner,
  ListRow,
  PageHeader,
  StatusPill,
  Switch,
  Tabs,
  useConfirm,
  useToast,
  type Status,
} from '../components';
import { FolderOpen, Info, Plug, Power, RefreshCw, ShieldCheck, Trash } from '../components/icons';
import { trustRemovable, trustResultText, trustSummaryText } from '../operation';
import { mapError, type MappedError } from '../state/errorMap';
import { applyTheme } from '../state/theme';
import type { StatusState } from '../state/useStatus';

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
 * Start at login, close to tray, bring services back at login, the theme, the ports, the data
 * folder, the local CA, the version and "Remove CK Dev from this computer".
 */
export function SettingsPage({ bridge, status }: SettingsPageProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const [info, setInfo] = useState<SettingsInfo | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [saving, setSaving] = useState(false);
  const [ports, setPorts] = useState<PortInfo[] | null>(null);
  const [dataFolder, setDataFolder] = useState<string | null>(null);
  const [version, setVersion] = useState<string | null>(null);
  const [trust, setTrust] = useState<TrustInfo | null>(null);
  const [trustBusy, setTrustBusy] = useState(false);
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
    bridge.appInfo().then(
      (next) => active && setVersion(next.version),
      (reason: unknown) => console.error('app_info failed', reason),
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  const loadTrust = useCallback(
    () =>
      bridge.trustStatus().then(setTrust, (reason: unknown) => {
        setTrust(null);
        console.error('trust_status failed', reason);
      }),
    [bridge],
  );
  useEffect(() => {
    void loadTrust();
  }, [loadTrust]);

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

  const removeCa = async () => {
    const ok = await confirm({
      title: 'Remove the local CA from all stores?',
      message:
        'It is taken out of the system store and every browser store, after one system prompt. HTTPS on .test sites stops being trusted until you trust it again.',
      confirmLabel: 'Remove CA',
      destructive: true,
    });
    if (!ok) return;
    setTrustBusy(true);
    try {
      toast.show({ kind: 'success', text: trustResultText(await bridge.trustRemove()) });
    } catch (reason: unknown) {
      fail(reason);
    } finally {
      await loadTrust();
      setTrustBusy(false);
    }
  };

  const openFolder = () => {
    bridge.openDataFolder().catch(fail);
  };

  const stored = info?.settings;
  const supported = info?.start_at_login_supported ?? false;
  const trusted = trust?.status === 'current';

  return (
    <>
      <PageHeader title="Settings" />
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      <Card title="Startup and window" aria-label="Startup and window">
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
        </div>
      </Card>

      <Card title="Appearance" aria-label="Appearance">
        <div className="settings-theme">
          <span className="settings-theme-label">Theme</span>
          <Tabs
            label="Theme"
            options={THEMES}
            value={stored?.theme ?? 'system'}
            onChange={(theme) => stored && !saving && save({ ...stored, theme })}
          />
        </div>
      </Card>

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

      <Card
        title="Local certificate authority"
        aria-label="Local certificate authority"
        className="list-wrap"
        flush
      >
        <ul className="list">
          <ListRow
            icon={ShieldCheck}
            title={
              <>
                HTTPS for .test sites{' '}
                {trust && (
                  <StatusPill
                    status={trusted ? 'running' : 'stopped'}
                    label={
                      trusted
                        ? 'Trusted'
                        : trust.status === 'not_installed'
                          ? 'Not installed'
                          : 'Not fully trusted'
                    }
                  />
                )}
              </>
            }
            subtitle={trust ? trustSummaryText(trust.stores) : 'Checking…'}
            trailing={
              <Button
                size="sm"
                variant="danger"
                icon={Trash}
                disabled={trustBusy || !trustRemovable(trust)}
                loading={trustBusy}
                onClick={() => void removeCa()}
              >
                Remove CA from all stores
              </Button>
            }
          />
        </ul>
      </Card>

      <Card title="About" aria-label="About" className="list-wrap" flush>
        <ul className="list">
          <ListRow
            icon={Info}
            title="CK Dev"
            subtitle={version === null ? 'Loading…' : `Version ${version}`}
          />
        </ul>
      </Card>

      <RemoveFromComputer bridge={bridge} />
    </>
  );
}

/**
 * The package removal that finishes the job (`ck_core::uninstall::REMOVE_PACKAGE_COMMAND`); it
 * needs the system password.
 */
const REMOVE_PACKAGE_COMMAND = 'sudo apt remove ck-dev';

/**
 * "Remove CK Dev from this computer": the user-level half of the uninstall (no system prompt).
 * It stops the engine, takes the local CA out of the browser stores and removes start at login,
 * and with the box ticked deletes the data folder. Then it shows the package command and quits.
 */
function RemoveFromComputer({ bridge }: { bridge: Bridge }) {
  const confirm = useConfirm();
  const purge = useRef(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<UninstallResult | null>(null);
  const [error, setError] = useState<MappedError | null>(null);

  const remove = async () => {
    purge.current = false;
    const ok = await confirm({
      title: 'Remove CK Dev from this computer?',
      message: (
        <RemoveChoice
          onChange={(on) => {
            purge.current = on;
          }}
        />
      ),
      confirmLabel: 'Remove',
      destructive: true,
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      setResult(await bridge.removeFromComputer(purge.current));
    } catch (reason: unknown) {
      setError(mapError(reason));
    } finally {
      setBusy(false);
    }
  };

  const quit = () => {
    bridge.quitApp().catch((reason: unknown) => setError(mapError(reason)));
  };

  return (
    <Card
      title="Remove CK Dev from this computer"
      aria-label="Remove CK Dev from this computer"
      actions={
        result === null && (
          <Button
            size="sm"
            variant="danger"
            icon={Trash}
            disabled={busy}
            loading={busy}
            onClick={() => void remove()}
          >
            Remove CK Dev…
          </Button>
        )
      }
    >
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {result === null ? (
        <p className="muted">
          Stops the engine, removes the local CA from your browsers and turns off start at login.
          Your site folders are never touched.
        </p>
      ) : (
        <Banner
          kind={result.problems.length > 0 ? 'warning' : 'info'}
          title="One step is left: remove the package"
          actions={
            <Button variant="primary" icon={Power} onClick={quit}>
              Quit CK Dev
            </Button>
          }
        >
          <p>
            Run this in a terminal. It stops every user&apos;s engine and removes the .test lines
            from the hosts file and the CA from the system store:
          </p>
          <p>
            <code className="mono settings-path">{REMOVE_PACKAGE_COMMAND}</code>
          </p>
          <p>
            {result.data_removed
              ? 'The data folder, with its databases and installed runtimes, was deleted.'
              : 'The data folder was kept.'}
          </p>
          {result.problems.length > 0 && (
            <ul>
              {result.problems.map((problem) => (
                <li key={problem}>Not done: {problem}</li>
              ))}
            </ul>
          )}
        </Banner>
      )}
    </Card>
  );
}

/**
 * The confirmation's body: what goes, and the choice to delete the data folder too (off at first).
 * The caller keeps the choice and reads it after the dialog closes.
 */
function RemoveChoice({ onChange }: { onChange: (purge: boolean) => void }) {
  const [checked, setChecked] = useState(false);
  return (
    <>
      <p>
        The engine stops, the local CA leaves your browsers&apos; stores and start at login is
        turned off. No system prompt is needed for this part.
      </p>
      <label className="field field-check">
        <input
          type="checkbox"
          checked={checked}
          onChange={(event) => {
            onChange(event.target.checked);
            setChecked(event.target.checked);
          }}
        />
        Also delete the data folder: every database and installed runtime goes with it
      </label>
      <p>Your site folders are never touched.</p>
    </>
  );
}

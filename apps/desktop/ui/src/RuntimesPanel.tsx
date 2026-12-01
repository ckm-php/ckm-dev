import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, InstalledInfo } from './bridge';
import { errorMessage } from './bridge/errors';
import { formatElapsed, operationLabel, type OperationVerb } from './operation';

const KNOWN_RUNTIMES = ['php', 'nginx', 'mysql'];

interface ActiveOperation {
  label: string;
  startedAt: number;
}

export function RuntimesPanel({ bridge }: { bridge: Bridge }) {
  const [installed, setInstalled] = useState<InstalledInfo[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [name, setName] = useState('');
  const [version, setVersion] = useState('');
  const [busy, setBusy] = useState(false);
  const [active, setActive] = useState<ActiveOperation | null>(null);
  const [now, setNow] = useState(0);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  // Only the newest reply is applied, so a refresh that was already in
  // flight cannot overwrite the list an action just changed.
  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    return bridge.installed().then(
      (entries) => {
        if (requestRef.current === request) {
          setInstalled(entries);
        }
      },
      (reason: unknown) => {
        if (requestRef.current === request) {
          setError(errorMessage(reason));
        }
      },
    );
  }, [bridge]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // A tick a second while an action runs, so the elapsed time on the
  // active-operation line counts up. A slow download is visible instead of
  // five silent minutes. The clock lives in state: the render stays pure,
  // and the first second shows as 0 s until the first tick.
  useEffect(() => {
    if (!active) {
      return;
    }
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active]);

  const run = useCallback(
    async (
      verb: OperationVerb,
      targetName: string,
      targetVersion: string,
      action: () => Promise<string>,
    ) => {
      if (busyRef.current) {
        return;
      }
      busyRef.current = true;
      setBusy(true);
      const startedAt = Date.now();
      setActive({ label: operationLabel(verb, targetName, targetVersion), startedAt });
      try {
        setNotice(await action());
        setError(null);
      } catch (reason: unknown) {
        setNotice(null);
        setError(errorMessage(reason));
      } finally {
        // The busy flag is released only after the refresh reply lands, so
        // no button re-enables against a stale list.
        await refresh();
        setActive(null);
        busyRef.current = false;
        setBusy(false);
      }
    },
    [refresh],
  );

  return (
    <section className="panel" aria-labelledby="runtimes-heading">
      <h2 id="runtimes-heading">Runtimes</h2>
      <p className="muted">
        Installed versions; the selected one runs. Installing, switching, updating and removing need
        the supervisor stopped.
      </p>
      {active && (
        <>
          <p className="notice" role="status">
            {active.label}
          </p>
          <p className="muted">{formatElapsed((now - active.startedAt) / 1000)} and counting</p>
        </>
      )}
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {notice && !active && (
        <p className="notice" role="status">
          {notice}
        </p>
      )}
      {installed.length > 0 ? (
        <table className="runtimes">
          <thead>
            <tr>
              <th>Name</th>
              <th>Version</th>
              <th>Actions</th>
            </tr>
          </thead>
          <tbody>
            {installed.map((entry) => (
              <tr key={`${entry.name}-${entry.version}`}>
                <td>{entry.name}</td>
                <td>
                  {entry.version}
                  {entry.selected && <span className="badge">selected</span>}
                </td>
                <td className="row-actions">
                  <button
                    type="button"
                    disabled={busy || entry.selected}
                    onClick={() =>
                      void run('Selecting', entry.name, entry.version, async () => {
                        await bridge.useRuntime(entry.name, entry.version);
                        return `${entry.name} ${entry.version} selected.`;
                      })
                    }
                  >
                    Use
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() =>
                      void run('Removing', entry.name, entry.version, async () => {
                        await bridge.uninstallRuntime(entry.name, entry.version);
                        return `${entry.name} ${entry.version} removed.`;
                      })
                    }
                  >
                    Uninstall
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <p className="muted">Nothing installed yet.</p>
      )}
      <form
        className="install-form"
        onSubmit={(event) => {
          event.preventDefault();
          void run('Installing', name.trim(), version.trim(), async () => {
            const result = await bridge.installRuntime(name.trim(), version.trim());
            return `${result.name} ${result.version}: ${result.outcome}.`;
          });
        }}
      >
        <label>
          Name
          <input
            list="known-runtimes"
            value={name}
            onChange={(event) => setName(event.target.value)}
            autoComplete="off"
            required
          />
          <datalist id="known-runtimes">
            {KNOWN_RUNTIMES.map((runtime) => (
              <option key={runtime} value={runtime} />
            ))}
          </datalist>
        </label>
        <label>
          Version
          <input
            value={version}
            onChange={(event) => setVersion(event.target.value)}
            placeholder="8.5.13-ck1"
            autoComplete="off"
            required
          />
        </label>
        <button type="submit" disabled={busy || name.trim() === '' || version.trim() === ''}>
          Install
        </button>
        <button
          type="button"
          disabled={busy || name.trim() === '' || version.trim() === ''}
          onClick={() =>
            void run('Updating', name.trim(), version.trim(), async () => {
              await bridge.updateRuntime(name.trim(), version.trim());
              return `${name.trim()} ${version.trim()} installed and selected.`;
            })
          }
        >
          Update
        </button>
      </form>
    </section>
  );
}

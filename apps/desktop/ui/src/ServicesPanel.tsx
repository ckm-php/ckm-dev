import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, StatusInfo } from './bridge';
import { canStart, canStop, errorMessage } from './bridge/errors';

const POLL_MS = 3000;

export function ServicesPanel({ bridge }: { bridge: Bridge }) {
  const [status, setStatus] = useState<StatusInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  // Only the newest reply is applied, so a poll that was already in flight
  // cannot overwrite the snapshot an action just refreshed.
  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    return bridge.status().then(
      (info) => {
        if (requestRef.current === request) {
          setStatus(info);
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
    // No poll ticks while an action runs, so a poll can never supersede the
    // action's own refresh.
    const timer = setInterval(() => {
      if (!busyRef.current) {
        void refresh();
      }
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  const run = useCallback(
    async (action: () => Promise<unknown>) => {
      if (busyRef.current) {
        return;
      }
      busyRef.current = true;
      setBusy(true);
      try {
        await action();
        setError(null);
      } catch (reason: unknown) {
        setError(errorMessage(reason));
      } finally {
        // The busy flag is released only after the refresh reply lands, so
        // no button re-enables against a stale snapshot.
        await refresh();
        busyRef.current = false;
        setBusy(false);
      }
    },
    [refresh],
  );

  return (
    <section className="panel" aria-labelledby="services-heading">
      <h2 id="services-heading">Services</h2>
      <p className="muted">
        {status?.supervisor
          ? `Supervisor: running (pid ${status.supervisor.pid}, ${status.supervisor.version})`
          : 'Supervisor: not running'}
      </p>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {status && !status.supervisor && (
        <p className="row-actions">
          <button
            type="button"
            disabled={busy}
            onClick={() => void run(() => bridge.startSupervisor())}
          >
            Start supervisor
          </button>
        </p>
      )}
      {status && status.services.length > 0 ? (
        <table className="services">
          <thead>
            <tr>
              <th>Service</th>
              <th>State</th>
              <th>Pid</th>
              <th>Port</th>
              <th>Since</th>
              <th>Actions</th>
            </tr>
          </thead>
          <tbody>
            {status.services.map((service) => (
              <tr key={service.id}>
                <td>{service.id}</td>
                <td>{service.state}</td>
                <td>{service.pid ?? '-'}</td>
                <td>{service.port}</td>
                <td>{service.since ?? '-'}</td>
                <td className="row-actions">
                  <button
                    type="button"
                    disabled={busy || !canStart(service.state)}
                    onClick={() => void run(() => bridge.startService(service.id))}
                  >
                    Start
                  </button>
                  <button
                    type="button"
                    disabled={busy || !canStop(service.state)}
                    onClick={() => void run(() => bridge.stopService(service.id))}
                  >
                    Stop
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <p className="muted">
          {status?.supervisor
            ? 'No services registered. Install a runtime below.'
            : 'Start the supervisor to see the services of your installed runtimes.'}
        </p>
      )}
      {status?.supervisor && (
        <p className="row-actions">
          <button
            type="button"
            disabled={busy}
            onClick={() => void run(() => bridge.stopSupervisor())}
          >
            Stop supervisor
          </button>
        </p>
      )}
    </section>
  );
}

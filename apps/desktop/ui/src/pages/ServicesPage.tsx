import { useState } from 'react';
import type { Bridge, StatusInfo } from '../bridge';
import { canStart, canStop } from '../bridge/errors';
import {
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  PageHeader,
  StatusPill,
  useConfirm,
  useToast,
} from '../components';
import { Play, Power, RotateCw, Server, Square } from '../components/icons';
import { applyLines } from '../operation';
import { mapError, type MappedError } from '../state/errorMap';
import { toStatus } from '../state/serviceStatus';
import type { StatusState } from '../state/useStatus';

/** A failed action, with Retry when the restart left services down. */
interface Failure {
  error: MappedError;
  title?: string;
  retry?: () => void;
}

interface ServicesPageProps {
  bridge: Bridge;
  status: StatusInfo | null;
  run: StatusState['run'];
  busy: boolean;
}

/** Each service as a row with its state and Start/Stop. Reads App's one status poller. */
export function ServicesPage({ bridge, status, run, busy }: ServicesPageProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const [failure, setFailure] = useState<Failure | null>(null);

  const act = (action: () => Promise<unknown>, success?: string) => {
    setFailure(null);
    run(action).then(
      () => success && toast.show({ kind: 'success', text: success }),
      (reason: unknown) => setFailure({ error: mapError(reason) }),
    );
  };

  // Retry restarts the engine with the services the user last left running: a second Apply
  // would remember only what runs now, so it could not bring back what the first one lost.
  const retryRestart = () => {
    setFailure(null);
    run(() => bridge.restartEngine()).then(
      () => toast.show({ kind: 'success', text: 'CK Dev engine: restarted; services are back' }),
      (reason: unknown) => setFailure({ error: mapError(reason), retry: retryRestart }),
    );
  };

  // Apply changes & restart puts back exactly the services that were running. A failure is
  // shown with Retry, never hidden behind a green card.
  const applyChanges = () => {
    setFailure(null);
    let lines: string[] = [];
    run(async () => {
      lines = applyLines(await bridge.applyRestart());
    }).then(
      () => {
        const [headline, ...failed] = lines;
        if (headline) toast.show({ kind: 'success', text: headline });
        if (failed.length > 0) {
          const text = failed.join('; ');
          setFailure({
            title: 'Not every service came back',
            error: { text, details: text },
            retry: retryRestart,
          });
        }
      },
      (reason: unknown) => setFailure({ error: mapError(reason), retry: retryRestart }),
    );
  };

  const stopService = async (id: string) => {
    const ok = await confirm({
      title: `Stop ${id}?`,
      message: 'Sites that use it stop answering until it starts again.',
      confirmLabel: 'Stop',
      destructive: true,
    });
    if (ok) act(() => bridge.stopService(id), `${id} stopped.`);
  };

  const engine = status?.supervisor;

  return (
    <>
      <PageHeader
        title="Services"
        subtitle={
          status === null
            ? 'Loading…'
            : engine
              ? `CK Dev engine running (${engine.version})`
              : 'CK Dev engine stopped'
        }
        actions={
          <Button icon={RotateCw} disabled={busy} onClick={applyChanges}>
            Apply changes &amp; restart
          </Button>
        }
      />
      <p className="page-intro">
        Apply changes &amp; restart renders site and runtime changes, then brings back exactly the
        services that were running.
      </p>
      {failure && (
        <ErrorBanner
          error={failure.error}
          title={failure.title}
          actions={
            failure.retry && (
              <Button size="sm" icon={RotateCw} disabled={busy} onClick={failure.retry}>
                Retry
              </Button>
            )
          }
          onDismiss={() => setFailure(null)}
        />
      )}
      {status && !engine && (
        <EmptyState
          icon={Power}
          title="Nothing is running"
          hint="Start the services your sites need: MySQL, their PHP versions and Nginx."
          action={
            <Button
              variant="primary"
              icon={Play}
              loading={busy}
              onClick={() => act(() => bridge.startAll(), 'Services started.')}
            >
              Start all services
            </Button>
          }
        />
      )}
      {engine && status.services.length === 0 && (
        <EmptyState
          icon={Server}
          title="No services yet"
          hint="Install a runtime on the Runtimes page to get its service."
        />
      )}
      {engine && status.services.length > 0 && (
        <Card flush>
          <div className="list">
            {status.services.map((service) => (
              <section key={service.id} className="list-row" aria-label={service.id}>
                <span className="list-row-icon">
                  <Server size={18} aria-hidden="true" />
                </span>
                <div className="list-row-text">
                  <h3 className="list-row-title">{service.id}</h3>
                  <p className="list-row-subtitle">
                    Port {service.port}
                    {service.pid !== null && ` · PID ${service.pid}`}
                  </p>
                </div>
                <div className="list-row-trailing">
                  <StatusPill status={toStatus(service.state)} />
                  {canStop(service.state) ? (
                    <Button
                      size="sm"
                      icon={Square}
                      disabled={busy}
                      onClick={() => void stopService(service.id)}
                    >
                      Stop
                    </Button>
                  ) : (
                    <Button
                      size="sm"
                      variant="primary"
                      icon={Play}
                      disabled={busy || !canStart(service.state)}
                      onClick={() =>
                        act(() => bridge.startService(service.id), `${service.id} started.`)
                      }
                    >
                      Start
                    </Button>
                  )}
                </div>
              </section>
            ))}
          </div>
        </Card>
      )}
    </>
  );
}

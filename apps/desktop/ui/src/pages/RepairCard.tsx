import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, TrustInfo } from '../bridge';
import {
  Button,
  Card,
  ErrorBanner,
  ListRow,
  StatusPill,
  useConfirm,
  useToast,
} from '../components';
import { FileText, ShieldCheck, Trash } from '../components/icons';
import {
  syncStatusLine,
  trustRemovable,
  trustResultText,
  trustStoreText,
  trustSummaryText,
} from '../operation';
import { mapError, type MappedError } from '../state/errorMap';

interface RepairCardProps {
  bridge: Bridge;
  title: string;
  /** Bumped by the page after a change that can move the hosts status (a site added or removed). */
  reloadKey?: number;
}

/**
 * The hosts file and the local CA, each with its status and its own sync:
 * the Repair actions for when the one-click setup did not cover something
 * (a browser opened later, a hosts file edited by hand). Remove CA appears
 * only when some store holds the CA.
 */
export function RepairCard({ bridge, title, reloadKey = 0 }: RepairCardProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const [hosts, setHosts] = useState<string | null>(null);
  const [trust, setTrust] = useState<TrustInfo | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  const load = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    return Promise.all([bridge.hostsStatus(), bridge.trustStatus()]).then(
      ([hostsStatus, trustStatus]) => {
        if (requestRef.current !== request) return;
        setHosts(hostsStatus.status);
        setTrust(trustStatus);
      },
      (reason: unknown) => {
        if (requestRef.current === request) setError(mapError(reason));
      },
    );
  }, [bridge]);

  useEffect(() => {
    void load();
  }, [load, reloadKey]);

  const run = async (action: () => Promise<string>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      toast.show({ kind: 'success', text: await action() });
    } catch (reason: unknown) {
      setError(mapError(reason));
    } finally {
      await load();
      busyRef.current = false;
      setBusy(false);
    }
  };

  const removeCa = async () => {
    const ok = await confirm({
      title: 'Remove the local CA?',
      message:
        'It is taken out of the system store and every browser store. HTTPS on .test sites stops being trusted until you trust it again.',
      confirmLabel: 'Remove CA',
      destructive: true,
    });
    if (ok) await run(async () => trustResultText(await bridge.trustRemove()));
  };

  const trusted = trust?.status === 'current';

  return (
    <Card title={title} aria-label={title} className="list-wrap" flush>
      {error && (
        <div className="card-banner">
          <ErrorBanner error={error} onDismiss={() => setError(null)} />
        </div>
      )}
      <ul className="list">
        <ListRow
          icon={FileText}
          title={
            <>
              Hosts file{' '}
              {hosts !== null && (
                <StatusPill
                  status={
                    hosts === 'current' ? 'running' : hosts === 'needs_sync' ? 'starting' : 'failed'
                  }
                  label={
                    hosts === 'current'
                      ? 'Current'
                      : hosts === 'needs_sync'
                        ? 'Needs a sync'
                        : 'Broken'
                  }
                />
              )}
            </>
          }
          subtitle={hosts === null ? 'Checking…' : syncStatusLine('hosts', hosts)}
          trailing={
            <Button
              size="sm"
              disabled={busy || hosts === null || hosts === 'current'}
              onClick={() =>
                void run(async () => syncStatusLine('hosts', (await bridge.hostsSync()).status))
              }
            >
              Sync hosts file
            </Button>
          }
        />
        <ListRow
          icon={ShieldCheck}
          title={
            <>
              Local certificate authority{' '}
              {trust && (
                <StatusPill
                  status={trusted ? 'running' : 'stopped'}
                  label={trusted ? 'Trusted' : 'Not fully trusted'}
                />
              )}
            </>
          }
          subtitle={
            trust ? (
              <>
                {trustSummaryText(trust.stores)}
                <span className="list-row-detail">{trustStoreText(trust.stores)}</span>
              </>
            ) : (
              'Checking…'
            )
          }
          trailing={
            <>
              {trustRemovable(trust) && (
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Trash}
                  disabled={busy}
                  onClick={() => void removeCa()}
                >
                  Remove CA
                </Button>
              )}
              <Button
                size="sm"
                variant={trusted ? 'secondary' : 'primary'}
                icon={ShieldCheck}
                disabled={busy || trust === null}
                onClick={() => void run(async () => trustResultText(await bridge.trustSync()))}
              >
                {trust?.status === 'not_installed' ? 'Trust the local CA' : 'Re-sync the CA'}
              </Button>
            </>
          }
        />
      </ul>
    </Card>
  );
}

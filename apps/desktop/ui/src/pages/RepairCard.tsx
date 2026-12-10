import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, StoreFailure, TrustInfo } from '../bridge';
import {
  Button,
  Card,
  ErrorBanner,
  ListRow,
  StatusPill,
  useConfirm,
  useToast,
} from '../components';
import { ShieldCheck, Trash, Wrench } from '../components/icons';
import { mapError, type MappedError } from '../state/errorMap';
import {
  hostsDetail,
  integrationLine,
  integrationPill,
  integrationState,
  repairResultText,
  trustDetails,
  trustNeedDetail,
  trustRemovable,
  trustRemovedText,
} from '../state/repairText';

interface RepairCardProps {
  bridge: Bridge;
}

/**
 * "System integration": the hosts file and the local CA as one status, each store behind
 * Details, one Repair (the site setup: at most one system prompt) and Remove CA.
 */
export function RepairCard({ bridge }: RepairCardProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const [hosts, setHosts] = useState<string | null>(null);
  const [trust, setTrust] = useState<TrustInfo | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  // What the last Repair could not change, shown beside each store in Details.
  const [failed, setFailed] = useState<StoreFailure[]>([]);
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
  }, [load]);

  const run = async (action: () => Promise<string>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    setFailed([]);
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
        'It leaves the system store and every browser store, after one system prompt. HTTPS on .test sites stops being trusted until you repair it.',
      confirmLabel: 'Remove CA',
      destructive: true,
    });
    if (ok) await run(async () => trustRemovedText(await bridge.trustRemove()));
  };

  const state = integrationState(hosts, trust);
  const details = [
    ...(hosts !== null ? [hostsDetail(hosts)] : []),
    ...(trust !== null ? [...trustNeedDetail(trust), ...trustDetails(trust, failed)] : []),
  ];

  return (
    <Card title="System integration" aria-label="System integration" className="list-wrap" flush>
      {error && (
        <div className="card-banner">
          <ErrorBanner error={error} onDismiss={() => setError(null)} />
        </div>
      )}
      <ul className="list">
        <ListRow
          icon={ShieldCheck}
          title={
            <>
              Hosts file and HTTPS <StatusPill {...integrationPill(state)} />
            </>
          }
          subtitle={
            <>
              {integrationLine(state, trust)}
              {details.length > 0 && (
                <details className="error-details store-details">
                  <summary>Details</summary>
                  <ul>
                    {details.map((line) => (
                      <li key={line}>{line}</li>
                    ))}
                  </ul>
                </details>
              )}
            </>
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
                variant={state === 'needs_repair' ? 'primary' : 'secondary'}
                icon={Wrench}
                disabled={busy || state === 'checking'}
                loading={busy}
                onClick={() => {
                  const neededRepair = state === 'needs_repair';
                  void run(async () => {
                    const result = await bridge.systemSetup();
                    setFailed(result.failed);
                    return repairResultText(result, neededRepair);
                  });
                }}
              >
                Repair
              </Button>
            </>
          }
        />
      </ul>
    </Card>
  );
}

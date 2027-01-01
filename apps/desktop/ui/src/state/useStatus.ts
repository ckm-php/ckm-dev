import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, StatusInfo } from '../bridge';
import { errorMessage } from '../bridge/errors';
import { singleRunner } from '../operation';

const POLL_MS = 3000;

export interface StatusState {
  status: StatusInfo | null;
  error: string | null;
  refresh: () => Promise<void>;
  /** `false` when another was running. */
  run: (action: () => Promise<unknown>) => Promise<boolean>;
  busy: boolean;
}

/** The one status poller, hoisted to App and shared with the sidebar and pages. */
export function useStatus(bridge: Bridge): StatusState {
  const [status, setStatus] = useState<StatusInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [runner] = useState(singleRunner);
  const requestRef = useRef(0);

  // Only the newest reply is applied.
  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    return bridge.status().then(
      (info) => {
        if (requestRef.current === request) {
          setStatus(info);
          setError(null);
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
    const timer = setInterval(() => {
      if (!runner.busy()) {
        void refresh();
      }
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [refresh, runner]);

  const run = useCallback(
    (action: () => Promise<unknown>) =>
      runner.run(async () => {
        setBusy(true);
        try {
          await action();
        } catch (reason: unknown) {
          setError(errorMessage(reason));
          throw reason;
        } finally {
          await refresh();
          setBusy(false);
        }
      }),
    [refresh, runner],
  );

  return { status, error, refresh, run, busy };
}

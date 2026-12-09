import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, StatusInfo } from '../bridge';
import { errorMessage } from '../bridge/errors';

const POLL_MS = 3000;

export interface StatusState {
  status: StatusInfo | null;
  error: string | null;
  /** Fetches a fresh snapshot now; resolves once it is applied. */
  refresh: () => Promise<void>;
  /** Runs an action with polling paused, then refreshes. */
  run: (action: () => Promise<unknown>) => Promise<void>;
  busy: boolean;
}

/** The one status poller, hoisted to App and shared with the sidebar and pages. */
export function useStatus(bridge: Bridge): StatusState {
  const [status, setStatus] = useState<StatusInfo | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  // Only the newest reply is applied, so an older poll cannot overwrite a newer snapshot.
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
      } catch (reason: unknown) {
        setError(errorMessage(reason));
        throw reason;
      } finally {
        await refresh();
        busyRef.current = false;
        setBusy(false);
      }
    },
    [refresh],
  );

  return { status, error, refresh, run, busy };
}

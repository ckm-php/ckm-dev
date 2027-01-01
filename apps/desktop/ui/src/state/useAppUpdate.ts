import { useEffect, useState } from 'react';
import type { AppUpdate, Bridge, StatusInfo } from '../bridge';

/**
 * One place for the app's update offer and phase. Polled with status too, since the start refresh
 * may finish late.
 */
export function useAppUpdate(bridge: Bridge, status: StatusInfo | null): AppUpdate | null {
  const [update, setUpdate] = useState<AppUpdate | null>(null);
  // The returned unsubscribe is the cleanup.
  useEffect(() => bridge.onAppUpdate(setUpdate), [bridge]);
  useEffect(() => {
    let active = true;
    bridge.appUpdate().then(
      (next) => {
        if (active) setUpdate(next);
      },
      () => undefined,
    );
    return () => {
      active = false;
    };
  }, [bridge, status]);
  return update;
}

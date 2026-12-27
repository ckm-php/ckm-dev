import { useEffect, useState } from 'react';
import type { AppUpdate, Bridge, StatusInfo } from '../bridge';

/**
 * The app's own update, read in one place for the sidebar dot, the Dashboard and About: the offer
 * from this run's catalog refresh with its install phase (`AppUpdate.phase`), or null. Each phase
 * change arrives through `bridge.onAppUpdate`; the offer is also read again with each status poll,
 * because the start's refresh may finish after the window opened. Installing is
 * `bridge.installAppUpdate()`.
 */
export function useAppUpdate(bridge: Bridge, status: StatusInfo | null): AppUpdate | null {
  const [update, setUpdate] = useState<AppUpdate | null>(null);
  // The returned unsubscribe is the effect's cleanup.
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

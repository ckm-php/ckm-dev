import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, CatalogListing } from '../bridge';
import { mapError, type MappedError } from './errorMap';

export interface CatalogState {
  listing: CatalogListing | null;
  /** True until the start-up refresh has settled. */
  loading: boolean;
  refreshing: boolean;
  /** The last network refresh failed; the cached rows are shown. */
  offline: boolean;
  /** When the last network refresh of this window run succeeded (ms since the epoch). */
  checkedAt: number | null;
  /** Why the last network refresh failed; null when it did not. */
  checkError: MappedError | null;
  /** The verified cache could not be read (for example it failed verification). */
  error: MappedError | null;
  clearError: () => void;
  /** Reads the verified cache again (after an action); rejects with the bridge's error. */
  reload: () => Promise<void>;
  /** Fetches the catalog over the network; rejects with the bridge's error. */
  refresh: () => Promise<void>;
  /**
   * Reads the cache again on a page change, so an install made elsewhere (Add site, the
   * launch's switch, `ck install`) shows; skipped while a refresh is in flight, which brings
   * a newer listing anyway.
   */
  revisit: () => void;
}

/**
 * The one catalog state, hoisted to App and shared by the Dashboard, the
 * Runtimes page and the sidebar badge: the cached listing first (instant,
 * offline-safe), then the one network check per app start (D10).
 */
export function useCatalog(bridge: Bridge): CatalogState {
  const [listing, setListing] = useState<CatalogListing | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [offline, setOffline] = useState(false);
  const [checkedAt, setCheckedAt] = useState<number | null>(null);
  const [checkError, setCheckError] = useState<MappedError | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const requestRef = useRef(0);
  const refreshingRef = useRef(false);

  // Only the newest reply is applied, so a refresh still in flight cannot overwrite the list
  // an action just changed.
  const reload = useCallback(async (): Promise<void> => {
    const request = ++requestRef.current;
    try {
      const found = await bridge.catalog();
      if (requestRef.current === request) {
        setListing(found);
        setError(null);
      }
    } catch (reason: unknown) {
      if (requestRef.current === request) setError(mapError(reason));
      throw reason;
    }
  }, [bridge]);

  const refresh = useCallback(async (): Promise<void> => {
    const request = ++requestRef.current;
    refreshingRef.current = true;
    setRefreshing(true);
    try {
      const found = await bridge.refreshCatalog();
      if (requestRef.current === request) {
        setListing(found);
        setError(null);
      }
      setOffline(false);
      setCheckedAt(Date.now());
      setCheckError(null);
    } catch (reason: unknown) {
      setOffline(true);
      setCheckError(mapError(reason));
      throw reason;
    } finally {
      refreshingRef.current = false;
      setRefreshing(false);
    }
  }, [bridge]);

  const revisit = useCallback(() => {
    if (!refreshingRef.current) void reload().catch(() => undefined);
  }, [reload]);

  const clearError = useCallback(() => setError(null), []);

  useEffect(() => {
    let alive = true;
    void reload()
      .catch(() => undefined)
      .then(() => (alive ? refresh() : undefined))
      .catch(() => undefined)
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [reload, refresh]);

  return {
    listing,
    loading,
    refreshing,
    offline,
    checkedAt,
    checkError,
    error,
    clearError,
    reload,
    refresh,
    revisit,
  };
}

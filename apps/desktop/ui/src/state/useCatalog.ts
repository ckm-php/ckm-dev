import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, CatalogListing } from '../bridge';
import { mapError, type MappedError } from './errorMap';

export interface CatalogState {
  listing: CatalogListing | null;
  loading: boolean;
  refreshing: boolean;
  /** Cached rows are shown. */
  offline: boolean;
  /** Milliseconds since the epoch. */
  checkedAt: number | null;
  checkError: MappedError | null;
  /** The verified cache could not be read. */
  error: MappedError | null;
  clearError: () => void;
  reload: () => Promise<void>;
  refresh: () => Promise<void>;
  /** Rereads the cache on page change; skipped while a refresh runs. */
  revisit: () => void;
}

/** Held by App: cached listing first, then one network check per start (D10). */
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

  // Only the newest reply is applied.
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

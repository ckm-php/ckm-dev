import { useEffect, useRef, useState } from 'react';
import type { Bridge } from '../bridge';
import { mapError, type MappedError } from './errorMap';
import { FOLLOW_MS, appendChunk, viewFromTail, type LogView } from './logView';

export interface LogFollow {
  view: LogView | null;
  loading: boolean;
  error: MappedError | null;
  clearError: () => void;
  following: boolean;
  setFollowing: (following: boolean) => void;
}

/** Reads the end, then Follow polls while visible, one read at a time. A failure stops Follow. */
export function useLogFollow(
  bridge: Pick<Bridge, 'logTail' | 'logRead'>,
  id: string | null,
): LogFollow {
  const [loaded, setLoaded] = useState<{ id: string; view: LogView } | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [following, setFollowing] = useState(true);
  const [shownId, setShownId] = useState(id);
  // Reset while rendering so another log never shows old state.
  if (shownId !== id) {
    setShownId(id);
    setError(null);
    setFollowing(true);
  }
  const offsetRef = useRef(0);
  const loadedId = loaded?.id ?? null;

  useEffect(() => {
    if (id === null) return;
    let live = true;
    bridge.logTail(id, null).then(
      (chunk) => {
        if (!live) return;
        offsetRef.current = chunk.offset;
        setLoaded({ id, view: viewFromTail(chunk) });
      },
      (reason: unknown) => {
        if (live) setError(mapError(reason));
      },
    );
    return () => {
      live = false;
    };
  }, [bridge, id]);

  useEffect(() => {
    if (!following || id === null || loadedId !== id) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    function schedule() {
      timer = setTimeout(poll, FOLLOW_MS);
    }
    function poll() {
      if (!live || id === null) return;
      if (document.visibilityState !== 'visible') {
        schedule();
        return;
      }
      const reading = id;
      bridge.logRead(reading, offsetRef.current).then(
        (chunk) => {
          if (!live) return;
          offsetRef.current = chunk.offset;
          setLoaded((current) =>
            current?.id === reading
              ? { id: reading, view: appendChunk(current.view, chunk) }
              : current,
          );
          schedule();
        },
        (reason: unknown) => {
          if (!live) return;
          setError(mapError(reason));
          setFollowing(false);
        },
      );
    }
    schedule();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [bridge, following, id, loadedId]);

  const view = loaded?.id === id ? loaded.view : null;
  return {
    view,
    loading: id !== null && view === null && error === null,
    error,
    clearError: () => setError(null),
    following,
    setFollowing,
  };
}

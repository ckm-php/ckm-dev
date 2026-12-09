import { useSyncExternalStore } from 'react';
import { runFlow, type FlowBridge, type FlowState } from './addSiteFlow';

/** What the Sites page shows of the Add site flow. */
export interface AddSiteFlowSnapshot {
  /** The running or last finished flow; null when none is shown. */
  flow: FlowState | null;
  busy: boolean;
  /** Counts finished runs, so a page can reload what a run changed. */
  runs: number;
}

/**
 * The Add site flow, held by App rather than the Sites page, so leaving the
 * page keeps the running flow and its step list, and coming back shows it.
 * One run at a time: a second start while one runs is ignored. App watches
 * `runs` to refresh what a finished run changed, whichever page is open.
 */
export interface AddSiteFlowStore {
  subscribe(listener: () => void): () => void;
  /** The same object until something changes. */
  getSnapshot(): AddSiteFlowSnapshot;
  /** Runs (or resumes) a flow; null when one is already running. */
  run(start: FlowState, bridge: FlowBridge): Promise<FlowState | null>;
  /** Hides a finished flow; a running one stays. */
  close(): void;
}

export function createAddSiteFlowStore(): AddSiteFlowStore {
  let snapshot: AddSiteFlowSnapshot = { flow: null, busy: false, runs: 0 };
  const listeners = new Set<() => void>();

  const set = (patch: Partial<AddSiteFlowSnapshot>) => {
    snapshot = { ...snapshot, ...patch };
    for (const listener of listeners) listener();
  };

  return {
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    getSnapshot: () => snapshot,
    async run(start, bridge) {
      if (snapshot.busy) return null;
      set({ flow: start, busy: true });
      try {
        const finished = await runFlow(start, bridge, (flow) => set({ flow }));
        set({ flow: finished });
        return finished;
      } finally {
        set({ busy: false, runs: snapshot.runs + 1 });
      }
    },
    close() {
      if (!snapshot.busy) set({ flow: null });
    },
  };
}

export function useAddSiteFlow(store: AddSiteFlowStore): AddSiteFlowSnapshot {
  return useSyncExternalStore(store.subscribe, store.getSnapshot);
}

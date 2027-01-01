import { useSyncExternalStore } from 'react';
import { runFlow, type FlowBridge, type FlowState } from './addSiteFlow';

/** What the Sites page shows of the Add site flow. */
export interface AddSiteFlowSnapshot {
  flow: FlowState | null;
  busy: boolean;
  /** So a page can reload after a run. */
  runs: number;
}

/** Held by App; one run at a time. */
export interface AddSiteFlowStore {
  subscribe(listener: () => void): () => void;
  /** Same object until something changes. */
  getSnapshot(): AddSiteFlowSnapshot;
  /** Null when a flow is already running. */
  run(start: FlowState, bridge: FlowBridge): Promise<FlowState | null>;
  /** A running flow stays. */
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

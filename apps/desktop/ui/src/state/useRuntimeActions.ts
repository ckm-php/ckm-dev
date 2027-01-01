import { useCallback, useEffect, useRef, useState } from 'react';
import type { AdminerTarget, Bridge, CatalogRow, CatalogUpdate } from '../bridge';
import { useConfirm, useToast } from '../components';
import { operationLabel, type OperationVerb } from '../operation';
import { mapError, type MappedError } from './errorMap';
import { uninstallMessage, type RuntimeSlot } from './runtimeGroups';
import type { CatalogState } from './useCatalog';
import type { StatusState } from './useStatus';
import { buildText, versionText } from './versionText';

/** The one runtime action running in the window. */
export interface RuntimeOperation {
  slot: string;
  /** `Installing PHP 8.5.13…`. */
  label: string;
  startedAt: number;
}

/** The update whose notes are open, waiting for Update. */
export interface PendingUpdate {
  slot: RuntimeSlot;
  update: CatalogUpdate;
}

export interface RuntimeActions {
  /** The runtime action running now; null when none is. */
  active: RuntimeOperation | null;
  /** The clock for `active`'s elapsed time, ticking each second while it runs. */
  now: number;
  /** A runtime action runs, so every Install, Update and Uninstall waits. */
  busy: boolean;
  /** The last action's failure; App shows it above the page. */
  error: MappedError | null;
  clearError: () => void;
  install: (slot: RuntimeSlot, version: string) => void;
  /** Opens the update's change notes; their Update button runs it (`confirmUpdate`). */
  requestUpdate: (slot: RuntimeSlot, update: CatalogUpdate) => void;
  pending: PendingUpdate | null;
  confirmUpdate: () => void;
  cancelUpdate: () => void;
  /**
   * Asks, then uninstalls `row` of `slot`. `onConfirmed` runs once the user agreed, before the
   * removal starts: a dialog closes there, so the row shows the progress.
   */
  uninstall: (slot: RuntimeSlot, row: CatalogRow, onConfirmed?: () => void) => Promise<void>;
  /** Opens phpMyAdmin; it starts MySQL, PHP and Nginx when they are stopped. */
  openPhpMyAdmin: () => void;
  /** Opens Adminer on `target`; it starts what it needs, then waits for one Login click. */
  openAdminer: (target: AdminerTarget) => void;
  /** Starts Mailpit when stopped, then opens its inbox in the browser. */
  openMailInbox: () => void;
}

/**
 * The window's runtime actions, held by App so one runs at a time and its progress survives a page
 * change. Each action reloads the cached catalog and the status when it ends, whatever page is
 * open.
 */
export function useRuntimeActions(
  bridge: Bridge,
  catalog: Pick<CatalogState, 'reload'>,
  statusState: Pick<StatusState, 'refresh' | 'run'>,
): RuntimeActions {
  const toast = useToast();
  const confirm = useConfirm();
  const { reload } = catalog;
  const { refresh: refreshStatus, run: runService } = statusState;
  const [active, setActive] = useState<RuntimeOperation | null>(null);
  const [pending, setPending] = useState<PendingUpdate | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [now, setNow] = useState(0);
  const busyRef = useRef(false);

  useEffect(() => {
    if (!active) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active]);

  const run = useCallback(
    async (
      verb: OperationVerb,
      slot: RuntimeSlot,
      version: string,
      action: () => Promise<string>,
    ): Promise<void> => {
      if (busyRef.current) return;
      busyRef.current = true;
      setError(null);
      const startedAt = Date.now();
      setNow(startedAt);
      setActive({
        slot: slot.slot,
        label: operationLabel(verb, slot.product, versionText(version)),
        startedAt,
      });
      try {
        toast.show({ kind: 'success', text: await action() });
      } catch (reason: unknown) {
        setError(mapError(reason));
      } finally {
        // Released only after the reload lands, so no button re-enables against a stale list.
        await reload().catch((reason: unknown) => setError(mapError(reason)));
        void refreshStatus();
        setActive(null);
        busyRef.current = false;
      }
    },
    [reload, toast, refreshStatus],
  );

  const install = useCallback(
    (slot: RuntimeSlot, version: string) =>
      void run('Installing', slot, version, async () => {
        await bridge.installRuntime(slot.name, version);
        return `${slot.product} ${versionText(version)} is installed.`;
      }),
    [bridge, run],
  );

  const requestUpdate = useCallback(
    (slot: RuntimeSlot, update: CatalogUpdate) => setPending({ slot, update }),
    [],
  );

  const confirmUpdate = useCallback(() => {
    if (!pending) return;
    const { slot, update } = pending;
    setPending(null);
    void run('Updating', slot, update.newest, async () => {
      await bridge.updateRuntime(slot.name, update.newest);
      return `${slot.product} ${versionText(update.newest)} is now in use.`;
    });
  }, [bridge, pending, run]);

  const cancelUpdate = useCallback(() => setPending(null), []);

  const uninstall = useCallback(
    async (slot: RuntimeSlot, row: CatalogRow, onConfirmed?: () => void) => {
      const shown = `${slot.product} ${slot.leftovers.includes(row) ? buildText(row) : versionText(row.version)}`;
      const ok = await confirm({
        title: `Uninstall ${shown}?`,
        message: uninstallMessage(row.name),
        confirmLabel: 'Uninstall',
        destructive: true,
      });
      if (!ok) return;
      onConfirmed?.();
      await run('Removing', slot, row.version, async () => {
        await bridge.uninstallRuntime(row.name, row.version);
        return `${shown} removed.`;
      });
    },
    [bridge, confirm, run],
  );

  const openPhpMyAdmin = useCallback(() => {
    setError(null);
    runService(() => bridge.openPhpMyAdmin()).then(
      () => toast.show({ kind: 'success', text: 'phpMyAdmin is open in your browser.' }),
      (reason: unknown) => setError(mapError(reason)),
    );
  }, [bridge, runService, toast]);

  const openAdminer = useCallback(
    (target: AdminerTarget) => {
      setError(null);
      runService(() => bridge.openAdminer(target)).then(
        () =>
          toast.show({
            kind: 'success',
            text: 'Adminer is open in your browser. Press Login to continue.',
          }),
        (reason: unknown) => setError(mapError(reason)),
      );
    },
    [bridge, runService, toast],
  );

  const openMailInbox = useCallback(() => {
    setError(null);
    runService(() => bridge.openMailInbox()).then(
      () => toast.show({ kind: 'success', text: 'The mail inbox is open in your browser.' }),
      (reason: unknown) => setError(mapError(reason)),
    );
  }, [bridge, runService, toast]);

  const clearError = useCallback(() => setError(null), []);

  return {
    active,
    now,
    busy: active !== null,
    error,
    clearError,
    install,
    requestUpdate,
    pending,
    confirmUpdate,
    cancelUpdate,
    uninstall,
    openPhpMyAdmin,
    openAdminer,
    openMailInbox,
  };
}

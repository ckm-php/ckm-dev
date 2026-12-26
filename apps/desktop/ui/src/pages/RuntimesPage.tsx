import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, CatalogRow, CatalogUpdate } from '../bridge';
import {
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  Modal,
  PageHeader,
  Progress,
  StatusPill,
  Tabs,
  useConfirm,
  useToast,
} from '../components';
import {
  Boxes,
  CircleArrowUp,
  Code,
  Database,
  DatabaseZap,
  Download,
  ExternalLink,
  Globe,
  Mail,
  Package,
  RefreshCw,
  Settings,
  TableProperties,
  type IconType,
} from '../components/icons';
import { pageHref, runtimeHref, useRoute, type RuntimeTab } from '../nav';
import { catalogAgeText, formatElapsed, operationLabel, type OperationVerb } from '../operation';
import { mapError, type MappedError } from '../state/errorMap';
import {
  filterCounts,
  filterSlots,
  restartsServices,
  runtimeSlots,
  type RuntimeFilter,
  type RuntimeSlot,
} from '../state/runtimeGroups';
import { servicePill } from '../state/serviceStatus';
import type { CatalogState } from '../state/useCatalog';
import type { StatusState } from '../state/useStatus';
import {
  NO_CHANGE_NOTES,
  buildText,
  changeHeading,
  changesWithNotes,
  updateLabel,
  versionText,
} from '../state/versionText';
import { RuntimeDialog } from './RuntimeDialog';
import '../styles/runtimes.css';

interface ActiveOperation {
  slot: string;
  label: string;
  startedAt: number;
}

/** The update whose notes are open, waiting for Confirm. */
interface PendingUpdate {
  slot: RuntimeSlot;
  update: CatalogUpdate;
}

const ICONS: Record<string, IconType> = {
  php: Code,
  nginx: Globe,
  mysql: Database,
  valkey: DatabaseZap,
  mailpit: Mail,
  phpmyadmin: TableProperties,
  composer: Boxes,
};

const closeDialog = () => {
  window.location.hash = pageHref('runtimes');
};

/**
 * The runtimes as a store: one row per slot (each PHP line, Nginx, MySQL, Valkey, Mailpit) with
 * its version, its service's state and Install, Update or Settings, then the tool rows
 * (phpMyAdmin, Composer) with their version and no state; phpMyAdmin's row also opens it. Settings opens the runtime
 * dialog on its route (`#/runtimes/<slot>`). The listing is the App's shared catalog state
 * (cached rows, then the one start-up refresh, D10); Refresh fetches it again, and offline the
 * cached rows stay.
 */
interface RuntimesPageProps {
  bridge: Bridge;
  catalog: CatalogState;
  /** The App's one status poller, for the rows' states and the dialog's Service tab. */
  statusState: StatusState;
}

export function RuntimesPage({ bridge, catalog, statusState }: RuntimesPageProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const route = useRoute();
  const { refresh: refreshStatus } = statusState;
  const { listing, loading, refreshing, offline, reload } = catalog;
  const [error, setError] = useState<MappedError | null>(null);
  const [filter, setFilter] = useState<RuntimeFilter | null>(null);
  const [active, setActive] = useState<ActiveOperation | null>(null);
  const [pending, setPending] = useState<PendingUpdate | null>(null);
  const [now, setNow] = useState(0);
  const busyRef = useRef(false);

  const refresh = useCallback(() => {
    setError(null);
    catalog.refresh().catch((reason: unknown) => setError(mapError(reason)));
  }, [catalog]);

  // A tick a second while an action runs, so the elapsed time counts up.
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

  const rows = listing?.runtimes ?? [];
  const slots = runtimeSlots(rows, listing?.updates ?? []);
  const phpMyAdmin = slots.some((slot) => slot.name === 'phpmyadmin' && slot.current !== null);
  const open = route.runtime !== null ? slots.find((slot) => slot.slot === route.runtime) : null;

  // The dialog is for an installed slot only: an unknown slot, or one just uninstalled, goes back
  // to the list once the catalog has loaded and no action is running.
  const stale = route.runtime !== null && listing !== null && !open?.current && active === null;
  useEffect(() => {
    if (stale) closeDialog();
  }, [stale]);

  const install = (slot: RuntimeSlot, version: string) =>
    void run('Installing', slot, version, async () => {
      await bridge.installRuntime(slot.name, version);
      return `${slot.product} ${versionText(version)} is installed.`;
    });

  const confirmUpdate = () => {
    if (!pending) return;
    const { slot, update } = pending;
    setPending(null);
    void run('Updating', slot, update.newest, async () => {
      await bridge.updateRuntime(slot.name, update.newest);
      return `${slot.product} ${versionText(update.newest)} is now in use.`;
    });
  };

  const uninstall = async (slot: RuntimeSlot, row: CatalogRow) => {
    const shown = `${slot.product} ${slot.leftovers.includes(row) ? buildText(row) : versionText(row.version)}`;
    const ok = await confirm({
      title: `Uninstall ${shown}?`,
      message: 'Its files are removed from this computer. You can install it again later.',
      confirmLabel: 'Uninstall',
      destructive: true,
    });
    if (!ok) return;
    // Back to the list, where the row shows the progress and the page any failure.
    closeDialog();
    await run('Removing', slot, row.version, async () => {
      await bridge.uninstallRuntime(row.name, row.version);
      return `${shown} removed.`;
    });
  };

  const disabled = active !== null || refreshing;

  // It starts MySQL, PHP and Nginx when they are stopped, so it runs as a service action.
  const openPhpMyAdmin = () => {
    setError(null);
    statusState
      .run(() => bridge.openPhpMyAdmin())
      .then(
        () => toast.show({ kind: 'success', text: 'phpMyAdmin is open in your browser.' }),
        (reason: unknown) => setError(mapError(reason)),
      );
  };

  const actions = (slot: RuntimeSlot) => {
    if (active?.slot === slot.slot) {
      return (
        <div className="row-busy" role="status">
          <Progress label={active.label} />
          <span>
            {active.label} {formatElapsed((now - active.startedAt) / 1000)}
          </span>
        </div>
      );
    }
    const action = slot.action;
    return (
      <>
        {action?.kind === 'install' && (
          <Button
            size="sm"
            variant="primary"
            icon={Download}
            disabled={disabled}
            onClick={() => install(slot, action.version)}
          >
            Install
          </Button>
        )}
        {action?.kind === 'update' && (
          <Button
            size="sm"
            variant="primary"
            icon={CircleArrowUp}
            disabled={disabled}
            onClick={() => setPending({ slot, update: action.update })}
          >
            {updateLabel(action.update)}
          </Button>
        )}
        {slot.name === 'phpmyadmin' && slot.current && (
          <Button
            size="sm"
            icon={ExternalLink}
            disabled={disabled || statusState.busy}
            aria-label="Open phpMyAdmin"
            onClick={openPhpMyAdmin}
          >
            Open
          </Button>
        )}
        {slot.current && (
          <a className="btn btn-secondary btn-sm" href={runtimeHref(slot.slot)}>
            <Settings size={14} aria-hidden="true" />
            Settings
          </a>
        )}
      </>
    );
  };

  const statusOf = (slot: RuntimeSlot) => {
    if (!slot.current || slot.kind === 'tool') return null;
    const status = statusState.status;
    const service = status?.services.find((item) => item.id === slot.slot);
    return status === null ? (
      <StatusPill status="unknown" />
    ) : (
      <StatusPill {...servicePill(service)} />
    );
  };

  const counts = filterCounts(slots);
  // Installed by default once something is on disk; a fresh computer starts on All.
  const shown: RuntimeFilter = filter ?? (counts.installed > 0 ? 'installed' : 'all');
  const visible = filterSlots(slots, shown);
  const notes = pending ? changesWithNotes(pending.update.changes) : [];

  return (
    <>
      <PageHeader
        title="Runtimes"
        subtitle={
          listing
            ? `Catalog ${catalogAgeText(listing.age_seconds)}`
            : loading
              ? 'Loading the catalog…'
              : 'No catalog is cached yet'
        }
        actions={
          <Button
            icon={RefreshCw}
            loading={refreshing}
            disabled={active !== null}
            onClick={refresh}
          >
            Refresh
          </Button>
        }
      />
      <p className="page-intro">
        One version of each runtime (one per PHP line). Install and Update stop your services
        briefly and bring them back; Composer’s leave them running.
      </p>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {!error && catalog.error && (
        <ErrorBanner error={catalog.error} onDismiss={catalog.clearError} />
      )}
      {offline && (
        <Banner kind="warning" title="The network is unavailable">
          The cached list is shown.
        </Banner>
      )}
      {listing?.expired && (
        <Banner kind="danger" title="The cached catalog has expired">
          Installs are refused until a refresh succeeds.
        </Banner>
      )}
      {slots.length > 0 && (
        <Tabs
          label="Show runtimes"
          value={shown}
          onChange={setFilter}
          options={[
            { value: 'installed', label: 'Installed', count: counts.installed },
            { value: 'all', label: 'All', count: counts.all },
          ]}
        />
      )}
      {visible.length > 0 && (
        <Card flush aria-label="Runtimes">
          <ul className="list runtime-list">
            {visible.map((slot) => (
              <ListRow
                key={slot.slot}
                icon={ICONS[slot.name] ?? Package}
                title={slot.title}
                subtitle={slot.description}
                trailing={
                  <>
                    <span className="runtime-version">
                      {slot.kind === 'tool' && slot.current
                        ? `Installed ${versionText(slot.current.version)}`
                        : versionText((slot.current ?? slot.newest).version)}
                    </span>
                    <span className="runtime-status">{statusOf(slot)}</span>
                    <span className="runtime-row-actions">{actions(slot)}</span>
                  </>
                }
              />
            ))}
          </ul>
        </Card>
      )}
      {!loading && slots.length > 0 && visible.length === 0 && (
        <EmptyState
          icon={Package}
          title="Nothing installed yet"
          hint="Pick a runtime under All to install it."
          action={<Button onClick={() => setFilter('all')}>Show all</Button>}
        />
      )}
      {!loading && slots.length === 0 && (
        <EmptyState
          icon={Package}
          title="Nothing to show yet"
          hint="Refresh the catalog to see the runtimes for this computer."
        />
      )}
      {open?.current && (
        <RuntimeDialog
          key={open.slot}
          bridge={bridge}
          slot={open}
          tab={route.runtimeTab ?? 'service'}
          onTab={(tab: RuntimeTab) => {
            window.location.hash = runtimeHref(open.slot, tab);
          }}
          onClose={closeDialog}
          status={statusState.status}
          run={statusState.run}
          busy={statusState.busy || disabled}
          onUninstall={(row) => void uninstall(open, row)}
          phpMyAdmin={phpMyAdmin}
        />
      )}
      <Modal
        open={pending !== null}
        title={pending ? `${updateLabel(pending.update)}?` : ''}
        subtitle={
          pending
            ? `${pending.slot.product} ${versionText(pending.update.installed)} is replaced. ${
                restartsServices(pending.slot.name)
                  ? 'Your services stop briefly and come back.'
                  : 'Your services keep running.'
              }`
            : undefined
        }
        onClose={() => setPending(null)}
        footer={
          <>
            <Button onClick={() => setPending(null)}>Cancel</Button>
            <Button variant="primary" icon={CircleArrowUp} onClick={confirmUpdate}>
              Update
            </Button>
          </>
        }
      >
        {notes.length === 0 ? (
          <p className="muted">{NO_CHANGE_NOTES}</p>
        ) : (
          notes.map((change) => (
            <section key={change.version} aria-label={changeHeading(change)}>
              <h3 className="runtime-section-title">{changeHeading(change)}</h3>
              <p className="runtime-notes-text">{change.notes}</p>
            </section>
          ))
        )}
      </Modal>
    </>
  );
}

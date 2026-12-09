import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, CatalogRow } from '../bridge';
import {
  Banner,
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  PageHeader,
  Progress,
  StatusPill,
  Tabs,
  useConfirm,
  useToast,
} from '../components';
import { Download, Package, RefreshCw, Trash } from '../components/icons';
import {
  catalogAgeText,
  formatElapsed,
  operationLabel,
  runtimeRowAction,
  updateNotice,
  type OperationVerb,
} from '../operation';
import { mapError, type MappedError } from '../state/errorMap';
import { filterCounts, groupRuntimes, type RuntimeFilter } from '../state/runtimeGroups';
import type { CatalogState } from '../state/useCatalog';

interface ActiveOperation {
  key: string;
  label: string;
  startedAt: number;
}

const rowKey = (row: Pick<CatalogRow, 'name' | 'version'>) => `${row.name}@${row.version}`;

/**
 * Every version the signed catalog carries for this computer, grouped by
 * runtime, with Install / Update / Uninstall on the row. The listing is the
 * App's shared catalog state (cached rows, then the one start-up refresh,
 * D10); Refresh fetches it again, and offline the cached rows stay.
 */
export function RuntimesPage({ bridge, catalog }: { bridge: Bridge; catalog: CatalogState }) {
  const toast = useToast();
  const confirm = useConfirm();
  const { listing, loading, refreshing, offline, reload } = catalog;
  const [error, setError] = useState<MappedError | null>(null);
  const [filter, setFilter] = useState<RuntimeFilter | null>(null);
  const [active, setActive] = useState<ActiveOperation | null>(null);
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
      row: CatalogRow,
      action: () => Promise<string>,
      target = row.version,
    ): Promise<void> => {
      if (busyRef.current) return;
      busyRef.current = true;
      setError(null);
      const startedAt = Date.now();
      setNow(startedAt);
      setActive({
        key: rowKey(row),
        label: operationLabel(verb, row.name, target),
        startedAt,
      });
      try {
        toast.show({ kind: 'success', text: await action() });
      } catch (reason: unknown) {
        setError(mapError(reason));
      } finally {
        // Released only after the reload lands, so no button re-enables against a stale list.
        await reload().catch((reason: unknown) => setError(mapError(reason)));
        setActive(null);
        busyRef.current = false;
      }
    },
    [reload, toast],
  );

  const uninstall = async (row: CatalogRow) => {
    const ok = await confirm({
      title: `Uninstall ${row.name} ${row.version}?`,
      message: 'Its files are removed from this computer. You can install it again later.',
      confirmLabel: 'Uninstall',
      destructive: true,
    });
    if (!ok) return;
    await run('Removing', row, async () => {
      await bridge.uninstallRuntime(row.name, row.version);
      return `${row.name} ${row.version} removed.`;
    });
  };

  const disabled = active !== null || refreshing;

  const primaryAction = (row: CatalogRow) => {
    const action = runtimeRowAction(row, listing?.updates ?? [], listing?.runtimes ?? []);
    switch (action?.kind) {
      case 'install':
        return (
          <Button
            size="sm"
            variant="primary"
            icon={Download}
            disabled={disabled}
            onClick={() =>
              void run('Installing', row, async () => {
                const result = await bridge.installRuntime(row.name, row.version);
                return `${result.name} ${result.version}: ${result.outcome}.`;
              })
            }
          >
            Install
          </Button>
        );
      // One version per slot (round 25): an update replaces the version in use.
      case 'update':
        return (
          <Button
            size="sm"
            variant="primary"
            icon={Download}
            disabled={disabled}
            onClick={() =>
              void run(
                'Updating',
                row,
                async () => {
                  await bridge.updateRuntime(row.name, action.version);
                  return `${row.name} ${action.version} is now in use.`;
                },
                action.version,
              )
            }
          >
            Update to {action.version}
          </Button>
        );
      default:
        return null;
    }
  };

  const trailing = (row: CatalogRow) => {
    if (active?.key === rowKey(row)) {
      return (
        <div className="row-busy" role="status">
          <Progress label={active.label} />
          <span>
            {active.label} {formatElapsed((now - active.startedAt) / 1000)}
          </span>
        </div>
      );
    }
    return (
      <>
        {row.selected && <StatusPill status="running" label="In use" />}
        {primaryAction(row)}
        {row.installed && (
          <Button
            size="sm"
            variant="ghost"
            icon={Trash}
            disabled={disabled}
            onClick={() => void uninstall(row)}
          >
            Uninstall
          </Button>
        )}
      </>
    );
  };

  const rows = listing?.runtimes ?? [];
  const counts = filterCounts(rows);
  // Installed by default once something is on disk; a fresh computer starts on All.
  const shown: RuntimeFilter = filter ?? (counts.installed > 0 ? 'installed' : 'all');
  const groups = groupRuntimes(rows, shown);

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
        One version of each runtime (one per PHP line). Install, Update and Uninstall stop the CK
        Dev engine briefly and bring your services back.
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
      {listing && listing.updates.length > 0 && (
        <Banner kind="info" title="Updates available">
          <ul className="update-list" aria-label="Updates available">
            {listing.updates.map((update) => (
              <li key={`${update.name}-${update.newest}`}>{updateNotice(update)}</li>
            ))}
          </ul>
        </Banner>
      )}
      {rows.length > 0 && (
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
      {groups.map((group) => (
        <Card key={group.name} aria-label={group.name} title={group.name} flush>
          <ul className="list">
            {group.rows.map((row) => (
              <ListRow
                key={rowKey(row)}
                icon={Package}
                title={row.version}
                subtitle={row.license}
                trailing={trailing(row)}
              />
            ))}
          </ul>
        </Card>
      ))}
      {!loading && rows.length > 0 && groups.length === 0 && (
        <EmptyState
          icon={Package}
          title="Nothing installed yet"
          hint="Pick a version under All to install it."
          action={<Button onClick={() => setFilter('all')}>Show all</Button>}
        />
      )}
      {!loading && rows.length === 0 && (
        <EmptyState
          icon={Package}
          title="Nothing to show yet"
          hint="Refresh the catalog to see the versions for this computer."
        />
      )}
    </>
  );
}

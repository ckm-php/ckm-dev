import { useCallback, useEffect, useState } from 'react';
import { Banner, Button, Card, EmptyState, ErrorBanner, ListRow, PageHeader } from '../components';
import {
  Boxes,
  Code,
  Database,
  DatabaseZap,
  Globe,
  Hexagon,
  Mail,
  Package,
  RefreshCw,
  type IconType,
} from '../components/icons';
import { pageHref, runtimeHref, slotHref, useRoute, type RuntimeTab } from '../nav';
import { catalogAgeText } from '../operation';
import { mapError, type MappedError } from '../state/errorMap';
import {
  groupSlots,
  restartsServices,
  runtimeSlots,
  splitInstalled,
  type RuntimeSlot,
} from '../state/runtimeGroups';
import { versionText } from '../state/versionText';
import { RuntimeDialog, SlotStatusPill } from './RuntimeDialog';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/runtimes.css';

const ICONS: Record<string, IconType> = {
  nginx: Globe,
  valkey: DatabaseZap,
  composer: Boxes,
};

const closeDialog = () => {
  window.location.hash = pageHref('runtimes');
};

/**
 * The runtimes without a page of their own (Nginx, Valkey, Composer and any later name): installed
 * ones first, each row opening its dialog (`#/runtimes/<slot>`), then those the catalog offers to
 * install; a last card points at the PHP, Node, Database and Mail pages. The listing is the App's shared
 * catalog state (cached rows, then the one start-up refresh, D10); Refresh fetches it again, and
 * offline the cached rows stay.
 */
export function RuntimesPage({ bridge, catalog, statusState, actions }: RuntimePageProps) {
  const route = useRoute();
  const { listing, loading, refreshing, offline } = catalog;
  const [error, setError] = useState<MappedError | null>(null);

  const refresh = useCallback(() => {
    setError(null);
    catalog.refresh().catch((reason: unknown) => setError(mapError(reason)));
  }, [catalog]);

  const slots = groupSlots(
    runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []),
    'runtimes',
  );
  const open = route.runtime !== null ? slots.find((slot) => slot.slot === route.runtime) : null;

  // The dialog is for an installed slot only: an unknown slot, or one just uninstalled, goes back
  // to the list once the catalog has loaded and no action is running.
  const stale =
    route.runtime !== null && listing !== null && !open?.current && actions.active === null;
  useEffect(() => {
    if (stale) closeDialog();
  }, [stale]);

  const sections = splitInstalled(slots);
  const rowOf = (slot: RuntimeSlot) => (
    <ListRow
      key={slot.slot}
      icon={ICONS[slot.name] ?? Package}
      title={slot.title}
      subtitle={slot.description}
      href={slot.current ? slotHref(slot.slot) : undefined}
      trailing={
        <>
          <span className="runtime-version">
            {versionText((slot.current ?? slot.newest).version)}
          </span>
          <span className="runtime-status">
            <SlotStatusPill slot={slot} status={statusState.status} />
          </span>
          <span className="runtime-row-actions">
            <SlotActions slot={slot} actions={actions} disabled={refreshing} />
          </span>
        </>
      }
    />
  );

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
          <Button icon={RefreshCw} loading={refreshing} disabled={actions.busy} onClick={refresh}>
            Refresh
          </Button>
        }
      />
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
      {sections.installed.length > 0 && (
        <Card title="Installed" flush aria-label="Installed runtimes">
          <ul className="list runtime-list">{sections.installed.map(rowOf)}</ul>
        </Card>
      )}
      {sections.available.length > 0 && (
        <Card
          title="Available"
          description={
            sections.available.some((slot) => restartsServices(slot.name))
              ? 'Installing a service stops your services briefly and brings them back.'
              : undefined
          }
          flush
          aria-label="Available runtimes"
        >
          <ul className="list runtime-list">{sections.available.map(rowOf)}</ul>
        </Card>
      )}
      {!loading && slots.length === 0 && (
        <EmptyState
          icon={Package}
          title="Nothing to show yet"
          hint="Refresh the catalog to see the runtimes for this computer."
        />
      )}
      <Card title="On their own pages" flush aria-label="Runtimes on their own pages">
        <ul className="list">
          <ListRow
            icon={Code}
            title="PHP"
            subtitle="Versions, settings and extensions"
            href={pageHref('php')}
          />
          <ListRow
            icon={Hexagon}
            title="Node"
            subtitle="Node versions for your projects"
            href={pageHref('node')}
          />
          <ListRow
            icon={Database}
            title="Database"
            subtitle="MySQL, PostgreSQL and phpMyAdmin"
            href={pageHref('database')}
          />
          <ListRow icon={Mail} title="Mail" subtitle="Mailpit" href={pageHref('mail')} />
        </ul>
      </Card>
      {open?.current && (
        <RuntimeDialog
          key={open.slot}
          bridge={bridge}
          slot={open}
          tab={route.runtimeTab}
          onTab={(tab: RuntimeTab) => {
            window.location.hash = runtimeHref(open.slot, tab);
          }}
          onClose={closeDialog}
          status={statusState.status}
          run={statusState.run}
          busy={statusState.busy || actions.busy || refreshing}
          onUninstall={(row) => void actions.uninstall(open, row, closeDialog)}
        />
      )}
    </>
  );
}

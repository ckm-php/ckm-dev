import { useEffect, useState } from 'react';
import type { SiteInfo } from '../bridge';
import { Button, Card, EmptyState, ListRow, PageHeader } from '../components';
import { Code, Download } from '../components/icons';
import { PHP_TABS, phpHref, slotHref, type PhpTab } from '../nav';
import { chosenPhpLine, phpLines, runtimeSlots, type PhpLineRow } from '../state/runtimeGroups';
import { versionText } from '../state/versionText';
import { RuntimePanel, ServiceControls, SlotStatusPill } from './RuntimeDialog';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/php.css';

interface PhpPageProps extends RuntimePageProps {
  /** The route's line; null or not installed shows the newest installed line. */
  line: string | null;
  /** The route's tab; null shows Settings. */
  tab: PhpTab | null;
}

function sitesText(count: number): string {
  if (count === 0) return 'No sites';
  return `${count} ${count === 1 ? 'site' : 'sites'}`;
}

/** The installed version, else the one Install would bring, and the sites when they are known. */
function lineSubtitle(row: PhpLineRow, sitesKnown: boolean): string {
  const version = versionText((row.slot.current ?? row.slot.newest).version);
  return sitesKnown ? `${version} · ${sitesText(row.sites)}` : version;
}

/**
 * The PHP lines: one row per catalog line (installed first) with its version, state, how many sites
 * use it and Install or Update; an installed row chooses the line. Under them the chosen line's
 * Start, Stop and Restart and its tabs inline (Settings first). With no line installed, one
 * Install button for the newest.
 */
export function PhpPage({ bridge, catalog, statusState, actions, line, tab }: PhpPageProps) {
  // Null until read: a failed read hides the counts rather than claiming "No sites".
  const [sites, setSites] = useState<SiteInfo[] | null>(null);
  useEffect(() => {
    let active = true;
    bridge.sites().then(
      (found) => {
        if (active) setSites(found);
      },
      () => undefined,
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  const { listing, loading } = catalog;
  const slots = runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []);
  const rows = phpLines(slots, sites ?? []);
  const chosen = chosenPhpLine(rows, line);
  const selected = rows.find((row) => row.line === chosen) ?? null;
  const busy = statusState.busy || actions.busy;
  // Lines come newest first, so with none installed the first row is the newest.
  const newest = chosen === null ? (rows[0] ?? null) : null;
  const others = newest !== null ? rows.slice(1) : [];

  // "Other versions" sits under the page's main Install, so its buttons are secondary.
  const rowOf = (row: PhpLineRow, variant: 'primary' | 'secondary' = 'primary') => (
    <ListRow
      key={row.slot.slot}
      icon={Code}
      title={row.slot.title}
      subtitle={lineSubtitle(row, sites !== null)}
      href={row.slot.current ? phpHref(row.line) : undefined}
      current={row.line === chosen}
      trailing={
        <>
          <span className="php-row-status">
            <SlotStatusPill slot={row.slot} status={statusState.status} />
          </span>
          <SlotActions slot={row.slot} actions={actions} variant={variant} />
        </>
      }
    />
  );

  return (
    <>
      <PageHeader title="PHP" subtitle="Each site runs on its own PHP version." />
      {listing === null && (
        <p className="muted" role="status">
          {loading ? 'Loading the catalog…' : 'No catalog is cached yet.'}
        </p>
      )}
      {listing !== null && rows.length === 0 && (
        <EmptyState
          icon={Code}
          title="No PHP for this computer yet"
          hint="Refresh the catalog on the Runtimes page to see the versions."
        />
      )}
      {newest !== null && (
        <EmptyState
          icon={Code}
          title="No PHP installed yet"
          hint="Install PHP to serve your sites. You can add other versions later."
          action={
            actions.active?.slot === newest.slot.slot ? (
              <SlotActions slot={newest.slot} actions={actions} />
            ) : (
              <Button
                variant="primary"
                icon={Download}
                disabled={actions.busy}
                onClick={() => actions.install(newest.slot, newest.slot.newest.version)}
              >
                Install {newest.slot.title}
              </Button>
            )
          }
        />
      )}
      {others.length > 0 && (
        <Card title="Other versions" aria-label="Other PHP versions" flush>
          <ul className="list">{others.map((row) => rowOf(row, 'secondary'))}</ul>
        </Card>
      )}
      {selected !== null && (
        <Card title="Versions" aria-label="PHP versions" flush>
          <ul className="list">{rows.map((row) => rowOf(row))}</ul>
        </Card>
      )}
      {selected?.slot.current && (
        <Card
          key={selected.slot.slot}
          className="php-line"
          title={selected.slot.title}
          description={lineSubtitle(selected, sites !== null)}
          actions={<SlotStatusPill slot={selected.slot} status={statusState.status} />}
          aria-label={selected.slot.title}
        >
          <ServiceControls
            bridge={bridge}
            slot={selected.slot}
            status={statusState.status}
            run={statusState.run}
            busy={busy}
          />
          <RuntimePanel
            bridge={bridge}
            slot={selected.slot}
            tabs={PHP_TABS}
            tab={tab}
            onTab={(next) => {
              window.location.hash = slotHref(selected.slot.slot, next);
            }}
            status={statusState.status}
            run={statusState.run}
            busy={busy}
            onUninstall={(row) => void actions.uninstall(selected.slot, row)}
          />
        </Card>
      )}
    </>
  );
}

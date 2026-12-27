import { useEffect, useState } from 'react';
import type { SiteInfo, StatusInfo } from '../bridge';
import { Button, Card, EmptyState, ListRow, PageHeader, TabBar, TabPanel } from '../components';
import { Code, Download } from '../components/icons';
import { PHP_TABS, phpHref, slotHref, type PhpTab } from '../nav';
import { chosenPhpLine, phpLines, runtimeSlots, type PhpLineRow } from '../state/runtimeGroups';
import { servicePill } from '../state/serviceStatus';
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

// Outside the components, where the hooks lint does not read it as mutating a global.
function go(hash: string): void {
  window.location.hash = hash;
}

/** A line's service state as a dot; an unknown state says nothing to a screen reader. */
function LineState({ slot, status }: { slot: string; status: StatusInfo | null }) {
  const pill =
    status === null
      ? { status: 'unknown' as const }
      : servicePill(status.services.find((item) => item.id === slot));
  return (
    <span className={`php-tab-state status-${pill.status}`}>
      <span className="status-dot" aria-hidden="true" />
      {pill.status !== 'unknown' && (
        <span className="visually-hidden">, {pill.label ?? pill.status}</span>
      )}
    </span>
  );
}

/**
 * The PHP page: a tab per installed line, and under it the chosen line's Update, Start, Stop and
 * Restart and its tabs inline (Settings first). Lines not installed wait, folded, under Install
 * another version. With no line installed, one Install button for the newest.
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
  const installed = rows.filter((row) => row.slot.current !== null);
  // With none installed, the newest has the page's main Install, so the list leaves it out.
  const others = newest !== null ? rows.slice(1) : rows.filter((row) => row.slot.current === null);

  const rowOf = (row: PhpLineRow) => (
    <ListRow
      key={row.slot.slot}
      icon={Code}
      title={row.slot.title}
      subtitle={lineSubtitle(row, sites !== null)}
      trailing={<SlotActions slot={row.slot} actions={actions} variant="secondary" />}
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
      {newest !== null && others.length > 0 && (
        <Card title="Other versions" aria-label="Other PHP versions" flush>
          <ul className="list">{others.map(rowOf)}</ul>
        </Card>
      )}
      {selected?.slot.current && chosen !== null && (
        <>
          <TabBar
            idPrefix="php"
            label="PHP versions"
            tabs={installed.map((row) => ({
              value: row.line,
              label: row.slot.title,
              adornment: <LineState slot={row.slot.slot} status={statusState.status} />,
            }))}
            value={chosen}
            onChange={(next) => {
              go(phpHref(next, tab ?? undefined));
            }}
          />
          <TabPanel idPrefix="php" value={chosen}>
            <Card
              key={selected.slot.slot}
              className="php-line"
              title={selected.slot.title}
              description={lineSubtitle(selected, sites !== null)}
              actions={
                <>
                  <SlotActions slot={selected.slot} actions={actions} variant="secondary" />
                  <SlotStatusPill slot={selected.slot} status={statusState.status} />
                </>
              }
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
                  go(slotHref(selected.slot.slot, next));
                }}
                status={statusState.status}
                run={statusState.run}
                busy={busy}
                onUninstall={(row) => void actions.uninstall(selected.slot, row)}
              />
            </Card>
          </TabPanel>
        </>
      )}
      {selected !== null && others.length > 0 && (
        <details className="php-more">
          <summary>Install another version</summary>
          <Card aria-label="Install another version" flush>
            <ul className="list">{others.map(rowOf)}</ul>
          </Card>
        </details>
      )}
    </>
  );
}

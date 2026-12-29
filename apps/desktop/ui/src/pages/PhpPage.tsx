import { useEffect, useState } from 'react';
import type { SiteInfo, StatusInfo } from '../bridge';
import { Button, Card, EmptyState, ListRow, PageHeader } from '../components';
import { ChevronLeft, Code, Settings } from '../components/icons';
import { PHP_TABS, phpHref, slotHref, type PhpTab } from '../nav';
import { phpLines, runtimeSlots, type PhpLineRow } from '../state/runtimeGroups';
import { servicePill } from '../state/serviceStatus';
import { versionText } from '../state/versionText';
import { RuntimePanel, ServiceControls, SlotStatusPill } from './RuntimeDialog';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/php.css';

interface PhpPageProps extends RuntimePageProps {
  /** The route's line; null or not installed shows the list of lines. */
  line: string | null;
  /** The route's tab; null shows Settings. */
  tab: PhpTab | null;
}

function sitesText(count: number): string {
  if (count === 0) return 'No sites';
  return `${count} ${count === 1 ? 'site' : 'sites'}`;
}

/** The installed version and, when they are known, its sites; else the version Install brings. */
function lineSubtitle(row: PhpLineRow, sitesKnown: boolean): string {
  const { current, newest } = row.slot;
  if (current === null) return versionText(newest.version);
  const version = versionText(current.version);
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
    <span className={`php-line-state status-${pill.status}`}>
      <span className="status-dot" aria-hidden="true" />
      {pill.status !== 'unknown' && (
        <span className="visually-hidden">, {pill.label ?? pill.status}</span>
      )}
    </span>
  );
}

/**
 * The PHP page: every line the catalog offers, newest first, with Install or Update and, for an
 * installed line, Settings. `#/php/<line>` of an installed line shows that line's Update, Start,
 * Stop and Restart and its tabs (Settings first).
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
  const selected = rows.find((row) => row.line === line && row.slot.current !== null) ?? null;
  const busy = statusState.busy || actions.busy;

  return (
    <>
      {selected !== null && (
        <a className="back-link" href={phpHref()}>
          <ChevronLeft size={16} aria-hidden="true" />
          All PHP versions
        </a>
      )}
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
      {selected === null && rows.length > 0 && (
        <Card title="Versions" aria-label="Versions" flush>
          <ul className="list">
            {rows.map((row) => (
              <ListRow
                key={row.slot.slot}
                icon={Code}
                title={
                  <>
                    {row.slot.title}
                    {row.slot.current !== null && (
                      <LineState slot={row.slot.slot} status={statusState.status} />
                    )}
                  </>
                }
                subtitle={lineSubtitle(row, sites !== null)}
                trailing={
                  <>
                    <SlotActions slot={row.slot} actions={actions} variant="secondary" />
                    {row.slot.current !== null && (
                      <Button
                        size="sm"
                        icon={Settings}
                        aria-label={`Settings for ${row.slot.title}`}
                        onClick={() => {
                          go(phpHref(row.line));
                        }}
                      >
                        Settings
                      </Button>
                    )}
                  </>
                }
              />
            ))}
          </ul>
        </Card>
      )}
      {selected !== null && (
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
      )}
    </>
  );
}

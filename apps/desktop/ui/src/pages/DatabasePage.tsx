import { useState, type ReactNode } from 'react';
import { Button, Card, CopyLines, EmptyState, ListRow, PageHeader } from '../components';
import { Database, ExternalLink, TableProperties, Trash } from '../components/icons';
import {
  DATABASE_TABS,
  POSTGRESQL_TABS,
  slotHref,
  type DatabaseTab,
  type RuntimeTab,
} from '../nav';
import { connectionLines, runtimeSlots, type RuntimeSlot } from '../state/runtimeGroups';
import { versionText } from '../state/versionText';
import { RuntimePanel, ServiceControls, ServiceFacts } from './RuntimeDialog';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/topic.css';

/** Each server's fixed address (D15) and login; the address shows even while it is stopped. */
const SERVERS = {
  mysql: { address: '127.0.0.1:13306', user: 'root' },
  postgresql: { address: '127.0.0.1:15432', user: 'postgres' },
} as const;

interface DatabasePageProps extends RuntimePageProps {
  /** MySQL's tab from the route; null shows Settings. */
  tab: DatabaseTab | null;
}

/**
 * MySQL, phpMyAdmin and PostgreSQL: each server's state and controls with the lines an app's
 * `.env` needs, then each server's tabs inline. With nothing installed, each is one click.
 */
export function DatabasePage({ bridge, catalog, statusState, actions, tab }: DatabasePageProps) {
  const { listing } = catalog;
  const slots = runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []);
  const mysql = slots.find((slot) => slot.slot === 'mysql') ?? null;
  const postgresql = slots.find((slot) => slot.slot === 'postgresql') ?? null;
  const phpMyAdmin = slots.find((slot) => slot.slot === 'phpmyadmin') ?? null;
  const pmaInstalled = Boolean(phpMyAdmin?.current);
  const busy = statusState.busy || actions.busy;
  const mysqlRunning =
    statusState.status?.services.some(
      (service) => service.id === 'mysql' && service.state === 'running',
    ) ?? false;
  // The route's tab is MySQL's; PostgreSQL's stays with the page.
  const [postgresqlTab, setPostgresqlTab] = useState<RuntimeTab | null>(null);
  const server = { bridge, statusState, actions, busy };

  return (
    <>
      <PageHeader
        title="Database"
        subtitle="The MySQL and PostgreSQL servers for your sites, and phpMyAdmin."
      />
      {listing !== null && mysql === null && postgresql === null && phpMyAdmin === null && (
        <EmptyState
          icon={Database}
          title="Nothing to show yet"
          hint="Refresh the catalog on the Runtimes page to see the database servers for this computer."
        />
      )}
      {mysql !== null && (
        <ServerCard
          {...server}
          slot={mysql}
          {...SERVERS.mysql}
          extra={
            pmaInstalled && (
              // Start is the main button while MySQL is stopped; Open starts it anyway.
              <Button
                variant={mysqlRunning ? 'primary' : 'secondary'}
                icon={ExternalLink}
                disabled={busy}
                onClick={actions.openPhpMyAdmin}
              >
                Open phpMyAdmin
              </Button>
            )
          }
        />
      )}
      {phpMyAdmin !== null && (
        <Card
          title="phpMyAdmin"
          description="Browse and edit your MySQL databases in the browser."
          aria-label="phpMyAdmin"
          flush
        >
          <ul className="list">
            <PhpMyAdminRow slot={phpMyAdmin} actions={actions} busy={busy} />
          </ul>
        </Card>
      )}
      {postgresql !== null && (
        <ServerCard
          {...server}
          slot={postgresql}
          {...SERVERS.postgresql}
          note="Create a database first with createdb, for example createdb laravel."
        />
      )}
      {mysql?.current && (
        <ServerTabs
          {...server}
          slot={mysql}
          heading="MySQL settings, config and logs"
          tabs={DATABASE_TABS}
          tab={tab}
          onTab={(next) => {
            window.location.hash = slotHref('mysql', next);
          }}
        />
      )}
      {postgresql?.current && (
        <ServerTabs
          {...server}
          slot={postgresql}
          heading="PostgreSQL config and logs"
          tabs={POSTGRESQL_TABS}
          tab={postgresqlTab}
          onTab={setPostgresqlTab}
        />
      )}
    </>
  );
}

interface ServerProps {
  bridge: RuntimePageProps['bridge'];
  slot: RuntimeSlot;
  statusState: RuntimePageProps['statusState'];
  actions: RuntimePageProps['actions'];
  busy: boolean;
}

interface ServerCardProps extends ServerProps {
  address: string;
  user: string;
  /** The server's own buttons after Restart. */
  extra?: ReactNode;
  /** One more sentence above the `.env` lines. */
  note?: string;
}

/** One database server: an offer to install it, else its state, controls and `.env` lines. */
function ServerCard({
  bridge,
  slot,
  statusState,
  actions,
  busy,
  address,
  user,
  extra,
  note,
}: ServerCardProps) {
  if (!slot.current) {
    return (
      <EmptyState
        icon={Database}
        title={`${slot.title} is not installed`}
        hint={`Install it, and every site gets one ${slot.title} server on ${address}.`}
        action={<SlotActions slot={slot} actions={actions} />}
      />
    );
  }
  return (
    <Card
      title={slot.title}
      description={`Version ${versionText(slot.current.version)}`}
      actions={<SlotActions slot={slot} actions={actions} variant="secondary" />}
      aria-label={slot.title}
    >
      <div className="topic-body">
        <ServiceFacts slot={slot} status={statusState.status} />
        <ServiceControls
          bridge={bridge}
          slot={slot}
          status={statusState.status}
          run={statusState.run}
          busy={busy}
          extra={extra}
        />
        <p className="topic-note">
          Your sites reach it at <span className="mono">{address}</span> as{' '}
          <span className="mono">{user}</span>, with no password.
        </p>
        {note && <p className="topic-note">{note}</p>}
        <CopyLines
          lines={connectionLines(slot.name)}
          caption="For your app’s .env"
          label={`${slot.title} connection lines, read-only`}
          copied="Copied the connection lines."
        />
      </div>
    </Card>
  );
}

interface ServerTabsProps extends ServerProps {
  heading: string;
  tabs: readonly RuntimeTab[];
  tab: RuntimeTab | null;
  onTab: (tab: RuntimeTab) => void;
}

/** An installed server's tabs under their own heading. */
function ServerTabs({
  bridge,
  slot,
  statusState,
  actions,
  busy,
  heading,
  tabs,
  tab,
  onTab,
}: ServerTabsProps) {
  return (
    <section className="topic-tabs" aria-label={heading}>
      <h2 className="runtime-section-title">{heading}</h2>
      <RuntimePanel
        bridge={bridge}
        slot={slot}
        tabs={tabs}
        tab={tab}
        onTab={onTab}
        status={statusState.status}
        run={statusState.run}
        busy={busy}
        onUninstall={(row) => void actions.uninstall(slot, row)}
      />
    </section>
  );
}

interface PhpMyAdminRowProps {
  slot: RuntimeSlot;
  actions: RuntimePageProps['actions'];
  busy: boolean;
}

/** phpMyAdmin's one row: Install or Update, and once installed Open and Uninstall. */
function PhpMyAdminRow({ slot, actions, busy }: PhpMyAdminRowProps) {
  const current = slot.current;
  return (
    <ListRow
      icon={TableProperties}
      title={slot.title}
      subtitle={current ? `Installed ${versionText(current.version)}` : slot.description}
      trailing={
        <>
          <SlotActions slot={slot} actions={actions} variant="secondary" />
          {current && (
            <>
              <Button
                size="sm"
                icon={ExternalLink}
                disabled={busy}
                onClick={actions.openPhpMyAdmin}
              >
                Open
              </Button>
              <Button
                size="sm"
                variant="ghost"
                icon={Trash}
                disabled={busy}
                aria-label="Uninstall phpMyAdmin"
                onClick={() => void actions.uninstall(slot, current)}
              >
                Uninstall
              </Button>
            </>
          )}
        </>
      }
    />
  );
}

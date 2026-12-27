import { Button, Card, CopyLines, EmptyState, ListRow, PageHeader } from '../components';
import { Database, ExternalLink, TableProperties, Trash } from '../components/icons';
import { DATABASE_TABS, slotHref, type DatabaseTab } from '../nav';
import { connectionLines, runtimeSlots, type RuntimeSlot } from '../state/runtimeGroups';
import { versionText } from '../state/versionText';
import { RuntimePanel, ServiceControls, ServiceFacts } from './RuntimeDialog';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/topic.css';

/** MySQL's fixed address (D15); the port shows even while MySQL is stopped. */
const MYSQL_ADDRESS = '127.0.0.1:13306';

interface DatabasePageProps extends RuntimePageProps {
  /** The route's tab; null shows Settings. */
  tab: DatabaseTab | null;
}

/**
 * MySQL and phpMyAdmin: MySQL's state and controls with the lines an app's `.env` needs, the
 * phpMyAdmin row, then MySQL's tabs inline. With nothing installed, each is one click.
 */
export function DatabasePage({ bridge, catalog, statusState, actions, tab }: DatabasePageProps) {
  const { listing } = catalog;
  const slots = runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []);
  const mysql = slots.find((slot) => slot.slot === 'mysql') ?? null;
  const phpMyAdmin = slots.find((slot) => slot.slot === 'phpmyadmin') ?? null;
  const pmaInstalled = Boolean(phpMyAdmin?.current);
  const busy = statusState.busy || actions.busy;
  const mysqlRunning =
    statusState.status?.services.some(
      (service) => service.id === 'mysql' && service.state === 'running',
    ) ?? false;

  return (
    <>
      <PageHeader title="Database" subtitle="The MySQL server for your sites, and phpMyAdmin." />
      {listing !== null && mysql === null && phpMyAdmin === null && (
        <EmptyState
          icon={Database}
          title="Nothing to show yet"
          hint="Refresh the catalog on the Runtimes page to see MySQL for this computer."
        />
      )}
      {mysql !== null && !mysql.current && (
        <EmptyState
          icon={Database}
          title="MySQL is not installed"
          hint={`Install it, and every site gets one MySQL server on ${MYSQL_ADDRESS}.`}
          action={<SlotActions slot={mysql} actions={actions} />}
        />
      )}
      {mysql?.current && (
        <Card
          title={mysql.title}
          description={`Version ${versionText(mysql.current.version)}`}
          actions={<SlotActions slot={mysql} actions={actions} variant="secondary" />}
          aria-label={mysql.title}
        >
          <div className="topic-body">
            <ServiceFacts slot={mysql} status={statusState.status} />
            <ServiceControls
              bridge={bridge}
              slot={mysql}
              status={statusState.status}
              run={statusState.run}
              busy={busy}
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
            <p className="topic-note">
              Your sites reach it at <span className="mono">{MYSQL_ADDRESS}</span> as{' '}
              <span className="mono">root</span>, with no password.
            </p>
            <CopyLines
              lines={connectionLines('mysql')}
              caption="For your app’s .env"
              label="MySQL connection lines, read-only"
              copied="Copied the connection lines."
            />
          </div>
        </Card>
      )}
      {phpMyAdmin !== null && (
        <Card
          title="phpMyAdmin"
          description="Browse and edit your databases in the browser."
          aria-label="phpMyAdmin"
          flush
        >
          <ul className="list">
            <PhpMyAdminRow slot={phpMyAdmin} actions={actions} busy={busy} />
          </ul>
        </Card>
      )}
      {mysql?.current && (
        <section className="topic-tabs" aria-label={`${mysql.title} settings, config and logs`}>
          <RuntimePanel
            bridge={bridge}
            slot={mysql}
            tabs={DATABASE_TABS}
            tab={tab}
            onTab={(next) => {
              window.location.hash = slotHref('mysql', next);
            }}
            status={statusState.status}
            run={statusState.run}
            busy={busy}
            onUninstall={(row) => void actions.uninstall(mysql, row)}
          />
        </section>
      )}
    </>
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

import { useEffect, useState } from 'react';
import type { AdminerTarget, PasswordStatus } from '../bridge';
import { Button, Card, CopyLines, EmptyState, ListRow, PageHeader } from '../components';
import {
  ChevronLeft,
  Database,
  DatabaseZap,
  ExternalLink,
  Settings,
  TableProperties,
  Trash,
  type IconType,
} from '../components/icons';
import {
  DATABASE_TABS,
  databaseHref,
  pageHref,
  slotHref,
  type DatabaseSlot,
  type DatabaseTab,
} from '../nav';
import { passwordCalls } from '../state/databasePassword';
import { mapError, type MappedError } from '../state/errorMap';
import { connectionLines, runtimeSlots, type RuntimeSlot } from '../state/runtimeGroups';
import { versionText } from '../state/versionText';
import { RuntimePanel, ServiceControls, ServiceFacts, SlotStateDot } from './RuntimeDialog';
import { DatabasePasswordTab } from './RuntimeDialog/DatabasePasswordTab';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/runtimes.css';
import '../styles/topic.css';

/** Each server's fixed address (D15) and login; the address shows even while it is stopped. */
const SERVERS: Record<DatabaseSlot, { address: string; user: string | null; icon: IconType }> = {
  mysql: { address: '127.0.0.1:13306', user: 'root', icon: Database },
  postgresql: { address: '127.0.0.1:15432', user: 'postgres', icon: Database },
  valkey: { address: '127.0.0.1:16379', user: null, icon: DatabaseZap },
};

const ADMINER_TARGETS: Partial<Record<DatabaseSlot, AdminerTarget>> = {
  postgresql: 'postgresql',
  valkey: 'redis',
};

/** Adminer signs in with one click on its own page. */
const ADMINER_HINT = 'Press Login to continue.';

interface DatabasePageProps extends RuntimePageProps {
  /** The route's database; null shows the list. */
  database: DatabaseSlot | null;
  /** The route's tab; null shows the database's first. */
  tab: DatabaseTab | null;
}

function go(hash: string): void {
  window.location.hash = hash;
}

/**
 * The Database page: the database servers and the tools that browse them. `#/database/<slot>`
 * shows one server's state and controls, the lines an app's `.env` needs and its tabs.
 */
export function DatabasePage({ database, tab, ...props }: DatabasePageProps) {
  const { catalog } = props;
  const slots = runtimeSlots(catalog.listing?.runtimes ?? [], catalog.listing?.updates ?? []);
  const find = (id: string) => slots.find((slot) => slot.slot === id) ?? null;
  const selected = database !== null ? find(database) : null;

  return (
    <>
      {database !== null && selected !== null && (
        <a className="back-link" href={pageHref('database')}>
          <ChevronLeft size={16} aria-hidden="true" />
          All databases
        </a>
      )}
      <PageHeader
        title="Database"
        subtitle="MySQL, PostgreSQL and Redis (Valkey) for your sites, and the tools to browse them."
      />
      {database !== null && selected !== null ? (
        <DatabaseView
          key={database}
          {...props}
          database={database}
          slot={selected}
          tool={find(database === 'mysql' ? 'phpmyadmin' : 'adminer')}
          tab={tab}
        />
      ) : (
        <DatabaseList {...props} find={find} />
      )}
    </>
  );
}

interface DatabaseListProps extends RuntimePageProps {
  find: (id: string) => RuntimeSlot | null;
}

function DatabaseList({ catalog, statusState, actions, find }: DatabaseListProps) {
  const servers = (Object.keys(SERVERS) as DatabaseSlot[]).flatMap((database) => {
    const slot = find(database);
    return slot === null ? [] : [{ database, slot }];
  });
  const phpMyAdmin = find('phpmyadmin');
  const adminer = find('adminer');
  const busy = statusState.busy || actions.busy;

  if (servers.length === 0 && phpMyAdmin === null && adminer === null) {
    return catalog.listing === null ? null : (
      <EmptyState
        icon={Database}
        title="Nothing to show yet"
        hint="Refresh the catalog on the Runtimes page to see the database servers for this computer."
      />
    );
  }

  return (
    <>
      {servers.length > 0 && (
        <Card title="Databases" aria-label="Databases" flush>
          <ul className="list runtime-list">
            {servers.map(({ database, slot }) => (
              <ListRow
                key={database}
                icon={SERVERS[database].icon}
                title={
                  <>
                    {slot.title}
                    {slot.current && <SlotStateDot slot={slot.slot} status={statusState.status} />}
                  </>
                }
                subtitle={`${versionText((slot.current ?? slot.newest).version)} · ${SERVERS[database].address}`}
                href={slot.current ? databaseHref(database) : undefined}
                trailing={
                  <>
                    <SlotActions slot={slot} actions={actions} variant="secondary" />
                    {slot.current && (
                      <Button
                        size="sm"
                        icon={Settings}
                        aria-label={`Settings for ${slot.title}`}
                        onClick={() => go(databaseHref(database))}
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
      {(phpMyAdmin !== null || adminer !== null) && (
        <Card title="Tools" aria-label="Tools" flush>
          <ul className="list runtime-list">
            {phpMyAdmin !== null && (
              <ToolRow
                slot={phpMyAdmin}
                icon={TableProperties}
                actions={actions}
                busy={busy}
                opens={[{ label: 'Open', open: actions.openPhpMyAdmin }]}
              />
            )}
            {adminer !== null && (
              <ToolRow
                slot={adminer}
                icon={TableProperties}
                hint={ADMINER_HINT}
                actions={actions}
                busy={busy}
                opens={[
                  {
                    label: 'Open for PostgreSQL',
                    open: () => actions.openAdminer('postgresql'),
                  },
                  { label: 'Open for Redis', open: () => actions.openAdminer('redis') },
                ]}
              />
            )}
          </ul>
        </Card>
      )}
    </>
  );
}

interface ToolRowProps {
  slot: RuntimeSlot;
  icon: IconType;
  /** What to do once it is open. */
  hint?: string;
  opens: { label: string; open: () => void }[];
  actions: RuntimePageProps['actions'];
  busy: boolean;
}

/** A tool's one row: Install or Update, and once installed its Open buttons and Uninstall. */
function ToolRow({ slot, icon, hint, opens, actions, busy }: ToolRowProps) {
  const current = slot.current;
  const installed = current && `Installed ${versionText(current.version)}`;
  return (
    <ListRow
      icon={icon}
      title={slot.title}
      subtitle={installed ? [installed, hint].filter(Boolean).join(' · ') : slot.description}
      trailing={
        <>
          <SlotActions slot={slot} actions={actions} variant="secondary" />
          {current && (
            <>
              {opens.map(({ label, open }) => (
                <Button key={label} size="sm" icon={ExternalLink} disabled={busy} onClick={open}>
                  {label}
                </Button>
              ))}
              <Button
                size="sm"
                variant="ghost"
                icon={Trash}
                disabled={busy}
                aria-label={`Uninstall ${slot.title}`}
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

interface DatabaseViewProps extends RuntimePageProps {
  database: DatabaseSlot;
  slot: RuntimeSlot;
  /** phpMyAdmin for MySQL, Adminer for the others; null when the catalog has none. */
  tool: RuntimeSlot | null;
  tab: DatabaseTab | null;
}

/** One database server: an offer to install it, else one card with its controls and tabs. */
function DatabaseView({
  bridge,
  statusState,
  actions,
  database,
  slot,
  tool,
  tab,
}: DatabaseViewProps) {
  const [password, setPassword] = useState<PasswordStatus | null>(null);
  const [passwordError, setPasswordError] = useState<MappedError | null>(null);
  const installed = slot.current !== null;

  useEffect(() => {
    if (database === 'valkey' || !installed) return;
    let live = true;
    passwordCalls(bridge, database)
      .status()
      .then(
        (found) => {
          if (live) setPassword(found);
        },
        (reason: unknown) => {
          if (live) setPasswordError(mapError(reason));
        },
      );
    return () => {
      live = false;
    };
  }, [bridge, database, installed]);

  const { address, user, icon } = SERVERS[database];
  if (!slot.current) {
    return (
      <EmptyState
        icon={icon}
        title={`${slot.title} is not installed`}
        hint={`Install it, and every site gets one ${slot.title} server on ${address}.`}
        action={<SlotActions slot={slot} actions={actions} />}
      />
    );
  }

  const busy = statusState.busy || actions.busy;
  const running =
    statusState.status?.services.some(
      (service) => service.id === slot.slot && service.state === 'running',
    ) ?? false;
  const adminerTarget = ADMINER_TARGETS[database];
  const open =
    adminerTarget === undefined
      ? { label: 'Open phpMyAdmin', run: actions.openPhpMyAdmin }
      : { label: 'Open Adminer', run: () => actions.openAdminer(adminerTarget) };
  // Undefined until the read answers; Redis never asks for a password.
  const asksPassword = database === 'valkey' ? false : password?.password;
  const passwordTab = database !== 'valkey' && (
    <DatabasePasswordTab
      bridge={bridge}
      database={database}
      status={password}
      readError={passwordError}
      onChange={setPassword}
      running={running}
      run={statusState.run}
      busy={busy}
    />
  );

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
          extra={
            tool?.current && (
              // Start is the main button while the server is stopped; Open starts it anyway.
              <Button
                variant={running ? 'primary' : 'secondary'}
                icon={ExternalLink}
                disabled={busy}
                onClick={open.run}
              >
                {open.label}
              </Button>
            )
          }
        />
        {tool?.current && adminerTarget !== undefined && (
          <p className="topic-note">
            {asksPassword
              ? 'Adminer opens in your browser: enter your password, then press Login.'
              : `Adminer opens in your browser. ${ADMINER_HINT}`}
          </p>
        )}
        <p className="topic-note">
          Your sites reach it at <span className="mono">{address}</span>
          {user !== null && (
            <>
              {' '}
              as <span className="mono">{user}</span>
            </>
          )}
          {asksPassword === undefined
            ? '.'
            : asksPassword
              ? ', with your password.'
              : ', with no password.'}
        </p>
        {database === 'postgresql' && (
          <p className="topic-note">
            Create a database first with createdb, for example createdb laravel.
          </p>
        )}
        {/* MySQL's lines read the same either way, so only PostgreSQL's wait for the read. */}
        {(database === 'mysql' || asksPassword !== undefined) && (
          <CopyLines
            lines={connectionLines(database, asksPassword)}
            caption="For your app’s .env"
            label={`${slot.title} connection lines, read-only`}
            copied="Copied the connection lines."
          />
        )}
        {database === 'mysql' && asksPassword && (
          <p className="topic-note">After DB_PASSWORD=, add your MySQL password.</p>
        )}
        <RuntimePanel
          bridge={bridge}
          slot={slot}
          tabs={DATABASE_TABS[database]}
          tab={tab}
          onTab={(next) => go(slotHref(slot.slot, next))}
          status={statusState.status}
          run={statusState.run}
          busy={busy}
          onUninstall={(row) => void actions.uninstall(slot, row)}
          settings={database === 'postgresql' && passwordTab}
          password={database === 'mysql' && passwordTab}
        />
      </div>
    </Card>
  );
}

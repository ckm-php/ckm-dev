import { useEffect, useState } from 'react';
import type { AppUpdate, Bridge, SiteInfo } from '../bridge';
import {
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  PageHeader,
  StatusPill,
  useToast,
} from '../components';
import {
  CircleArrowUp,
  ExternalLink,
  Globe,
  Inbox,
  Plus,
  Power,
  Server,
  TableProperties,
  Wrench,
} from '../components/icons';
import { ADD_SITE_HREF, pageHref, siteHref, slotHref } from '../nav';
import { mapError, type MappedError } from '../state/errorMap';
import { integrationState, siteLineText } from '../state/repairText';
import { runtimeServices, runtimeSlots, slotTitle } from '../state/runtimeGroups';
import { servicePill } from '../state/serviceStatus';
import { appUpdateView } from '../state/appUpdateView';
import { versionText } from '../state/versionText';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';

function go(href: string) {
  window.location.hash = href;
}

interface DashboardProps extends RuntimePageProps {
  /** The app's own update; null while there is none. */
  appUpdate: AppUpdate | null;
}

/** Whether the hosts file or the local CA needs repair; false until both reads answer. */
function useNeedsRepair(bridge: Bridge): boolean {
  const [repair, setRepair] = useState(false);
  // A failed read shows nothing here; Settings has the full card.
  useEffect(() => {
    let live = true;
    Promise.all([bridge.hostsStatus(), bridge.trustStatus()]).then(
      ([hosts, trust]) => {
        if (live) setRepair(integrationState(hosts.status, trust) === 'needs_repair');
      },
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [bridge]);
  return repair;
}

/**
 * The landing page: what needs attention (the app's update, a repair, runtime updates), the sites
 * with Open, the services by product name, and one-click shortcuts to phpMyAdmin and the inbox.
 */
export function DashboardPage({
  bridge,
  catalog,
  statusState,
  actions,
  appUpdate,
}: DashboardProps) {
  const toast = useToast();
  const { status } = statusState;
  const [sites, setSites] = useState<SiteInfo[] | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const repair = useNeedsRepair(bridge);

  useEffect(() => {
    let active = true;
    bridge.sites().then(
      (found) => {
        if (active) setSites(found);
      },
      () => {
        if (active) setSites([]);
      },
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  const slots = runtimeSlots(catalog.listing?.runtimes ?? [], catalog.listing?.updates ?? []);
  const updates = slots.filter((slot) => slot.action?.kind === 'update');
  const installed = (name: string) => slots.some((slot) => slot.slot === name && slot.current);
  const shortcuts = { phpMyAdmin: installed('phpmyadmin'), inbox: installed('mailpit') };
  const attention = appUpdate !== null || repair || updates.length > 0;
  const nothingYet =
    sites !== null &&
    sites.length === 0 &&
    catalog.listing !== null &&
    !slots.some((s) => s.current);

  const openSite = async (slug: string) => {
    try {
      const url = await bridge.siteOpen(slug);
      toast.show({ kind: 'success', text: `Opened ${url} in your browser.` });
    } catch (reason: unknown) {
      setError(mapError(reason));
    }
  };

  const engine = status?.supervisor;
  // A site's start-up command is shown on its site.
  const services = runtimeServices(status?.services ?? []);
  const header = (
    <PageHeader
      title="Dashboard"
      subtitle={
        status === null
          ? 'Loading…'
          : engine
            ? 'The CK Dev engine is running.'
            : 'The CK Dev engine is stopped.'
      }
      actions={
        !nothingYet && (
          <Button variant="primary" icon={Plus} onClick={() => go(ADD_SITE_HREF)}>
            Add site
          </Button>
        )
      }
    />
  );

  const attentionCard = attention && (
    <Card title="Attention" aria-label="Attention" flush>
      <ul className="list">
        {appUpdate && (
          <ListRow
            icon={CircleArrowUp}
            title={appUpdateView(appUpdate).title}
            subtitle={
              appUpdate.phase === 'available'
                ? 'See what is new and update on the About page.'
                : 'Follow the update on the About page.'
            }
            href={pageHref('about')}
          />
        )}
        {repair && (
          <ListRow
            icon={Wrench}
            title="The hosts file or HTTPS needs repair"
            subtitle="Repair it under System integration in Settings."
            href={pageHref('settings')}
          />
        )}
        {updates.map((slot) => (
          <ListRow
            key={slot.slot}
            icon={CircleArrowUp}
            title={`${slot.title} update`}
            subtitle={
              slot.action?.kind !== 'update' || !slot.current
                ? undefined
                : // A rebuild keeps the version; only our build changes.
                  slot.action.update.kind === 'rebuild'
                  ? `${versionText(slot.current.version)}: a new build`
                  : `${versionText(slot.current.version)} → ${versionText(slot.action.update.newest)}`
            }
            trailing={
              <SlotActions
                slot={slot}
                actions={actions}
                disabled={statusState.busy}
                variant="secondary"
              />
            }
          />
        ))}
      </ul>
    </Card>
  );

  if (nothingYet) {
    return (
      <>
        {header}
        {attentionCard}
        <EmptyState
          icon={Globe}
          title="Add your first site"
          hint="Pick a site directory. CK Dev installs what it needs and serves it at name.test."
          action={
            <Button variant="primary" icon={Plus} onClick={() => go(ADD_SITE_HREF)}>
              Add site
            </Button>
          }
        />
      </>
    );
  }

  return (
    <>
      {header}
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {attentionCard}
      <Card
        title="Sites"
        aria-label="Sites"
        actions={<a href={pageHref('sites')}>All sites</a>}
        flush
      >
        <ul className="list">
          {sites === null && <ListRow title="Loading…" />}
          {sites?.length === 0 && (
            <ListRow
              icon={Globe}
              title="No sites yet"
              subtitle="Add a site directory and CK Dev serves it at name.test."
            />
          )}
          {sites?.map((site) => (
            <ListRow
              key={site.slug}
              icon={Globe}
              title={site.domain}
              subtitle={siteLineText(site)}
              href={siteHref(site.slug)}
              trailing={
                <Button
                  size="sm"
                  icon={ExternalLink}
                  aria-label={`Open ${site.domain}`}
                  onClick={() => void openSite(site.slug)}
                >
                  Open
                </Button>
              }
            />
          ))}
        </ul>
      </Card>
      <Card title="Services" aria-label="Services" flush>
        <ul className="list">
          {status === null && <ListRow title="Loading…" />}
          {status && services.length === 0 && (
            <ListRow
              icon={Power}
              title={engine ? 'No services yet' : 'Nothing is running'}
              subtitle={
                engine
                  ? 'Install a runtime to get its service.'
                  : 'Start the CK Dev engine to run your services.'
              }
            />
          )}
          {services.map((service) => (
            <ListRow
              key={service.id}
              icon={Server}
              title={slotTitle(service.id)}
              href={slotHref(service.id)}
              trailing={<StatusPill {...servicePill(service)} />}
            />
          ))}
        </ul>
      </Card>
      {(shortcuts.phpMyAdmin || shortcuts.inbox) && (
        <Card title="Shortcuts" aria-label="Shortcuts">
          <div className="dashboard-shortcuts">
            {shortcuts.phpMyAdmin && (
              <Button
                icon={TableProperties}
                disabled={statusState.busy}
                onClick={actions.openPhpMyAdmin}
              >
                Open phpMyAdmin
              </Button>
            )}
            {shortcuts.inbox && (
              <Button icon={Inbox} disabled={statusState.busy} onClick={actions.openMailInbox}>
                Open mail inbox
              </Button>
            )}
          </div>
        </Card>
      )}
    </>
  );
}

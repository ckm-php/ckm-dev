import { useCallback, useEffect, useState } from 'react';
import type { AppUpdate, Bridge, SiteInfo, TrustInfo } from '../bridge';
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
import {
  integrationLine,
  integrationState,
  repairLabel,
  repairResultText,
  runRepair,
  siteLineText,
} from '../state/repairText';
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
  appUpdate: AppUpdate | null;
}

/** Also null until both reads answer. */
function useNeedsRepair(bridge: Bridge): { trust: TrustInfo | null; reload: () => void } {
  const [trust, setTrust] = useState<TrustInfo | null>(null);
  const [reads, setReads] = useState(0);
  // A failed read shows nothing; Settings has the card.
  useEffect(() => {
    let live = true;
    Promise.all([bridge.hostsStatus(), bridge.trustStatus()]).then(
      ([hosts, found]) => {
        if (live) setTrust(integrationState(hosts.status, found) === 'needs_repair' ? found : null);
      },
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [bridge, reads]);
  const reload = useCallback(() => setReads((count) => count + 1), []);
  return { trust, reload };
}

/** The landing page: attention items, sites, services and shortcuts. */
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
  const { trust: repair, reload: recheck } = useNeedsRepair(bridge);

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
  // A runtime action pauses the status poll.
  const busy = statusState.busy || actions.busy;
  const attention = appUpdate !== null || repair !== null || updates.length > 0;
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

  const repairNow = async () => {
    setError(null);
    const words: { done?: string } = {};
    try {
      await statusState.run(async () => {
        words.done = repairResultText(await runRepair(bridge, repair), true);
      });
      if (words.done) toast.show({ kind: 'success', text: words.done });
    } catch (reason: unknown) {
      setError(mapError(reason));
    } finally {
      recheck();
    }
  };

  const engine = status?.supervisor;
  // Start-up commands show on their site.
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
            subtitle={integrationLine('needs_repair', repair)}
            trailing={
              <Button size="sm" disabled={busy} onClick={() => void repairNow()}>
                {repairLabel(repair)}
              </Button>
            }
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
                  ? `${versionText(slot.current.version)}: a new build is available`
                  : `${versionText(slot.current.version)} → ${versionText(slot.action.update.newest)}`
            }
            trailing={
              <SlotActions slot={slot} actions={actions} disabled={busy} variant="secondary" />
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
        {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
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
              <Button icon={TableProperties} disabled={busy} onClick={actions.openPhpMyAdmin}>
                Open phpMyAdmin
              </Button>
            )}
            {shortcuts.inbox && (
              <Button icon={Inbox} disabled={busy} onClick={actions.openMailInbox}>
                Open mail inbox
              </Button>
            )}
          </div>
        </Card>
      )}
    </>
  );
}

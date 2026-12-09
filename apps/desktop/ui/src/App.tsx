import { useEffect, useState } from 'react';
import type { AppInfo, Bridge } from './bridge';
import { Banner, Button, ErrorBanner, Sidebar, Switch, useToast, type NavItem } from './components';
import {
  Globe,
  LayoutDashboard,
  Package,
  RotateCw,
  ScrollText,
  Server,
  Settings,
} from './components/icons';
import { pageHref, useRoute, type Route } from './nav';
import { DashboardPage } from './pages/DashboardPage';
import { LogsPage } from './pages/LogsPage';
import { RuntimesPage } from './pages/RuntimesPage';
import { ServicesPage } from './pages/ServicesPage';
import { SettingsPage } from './pages/SettingsPage';
import { SiteDetailsPage } from './pages/SiteDetailsPage';
import { SitesPage } from './pages/SitesPage';
import {
  createAddSiteFlowStore,
  useAddSiteFlow,
  type AddSiteFlowStore,
} from './state/addSiteFlowStore';
import { mapError } from './state/errorMap';
import { useCatalog, type CatalogState } from './state/useCatalog';
import { useStatus } from './state/useStatus';

/** The sidebar, with the Runtimes item counting the catalog's update notices (none at 0). */
function navItems(updates: number): NavItem[] {
  const badge =
    updates > 0 ? (
      <>
        <span className="sidebar-count" aria-hidden="true">
          {updates}
        </span>
        <span className="visually-hidden">
          , {updates} {updates === 1 ? 'update' : 'updates'} available
        </span>
      </>
    ) : undefined;
  return [
    { id: 'dashboard', label: 'Dashboard', icon: LayoutDashboard, href: pageHref('dashboard') },
    { id: 'sites', label: 'Sites', icon: Globe, href: pageHref('sites') },
    { id: 'services', label: 'Services', icon: Server, href: pageHref('services') },
    { id: 'runtimes', label: 'Runtimes', icon: Package, href: pageHref('runtimes'), badge },
    { id: 'logs', label: 'Logs', icon: ScrollText, href: pageHref('logs') },
    { id: 'settings', label: 'Settings', icon: Settings, href: pageHref('settings') },
  ];
}

interface AppProps {
  bridge: Bridge;
  isMock: boolean;
}

export function App({ bridge, isMock }: AppProps) {
  const route = useRoute();
  const statusState = useStatus(bridge);
  const catalog = useCatalog(bridge);
  const { revisit } = catalog;
  // A page change re-reads the cached catalog (never the network), so the rows, the Dashboard
  // and the badge follow installs made on other pages or outside the window.
  useEffect(() => revisit(), [route.page, revisit]);
  const { status, run, busy, refresh } = statusState;
  // The Add site flow lives here, so leaving the Sites page keeps it running. A finished run
  // started services and may have installed runtimes, so the status and the cached catalog are
  // read again, whichever page is open.
  const [flowStore] = useState(createAddSiteFlowStore);
  const { runs: flowRuns } = useAddSiteFlow(flowStore);
  useEffect(() => {
    if (flowRuns === 0) return;
    void refresh();
    revisit();
  }, [flowRuns, refresh, revisit]);
  const toast = useToast();
  const [info, setInfo] = useState<AppInfo | null>(null);

  useEffect(() => {
    let active = true;
    bridge.appInfo().then(
      (next) => {
        if (!active) return;
        document.title = next.name;
        setInfo(next);
      },
      (reason: unknown) => console.error('app_info failed', reason),
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  // The switch is Start all / Stop all: on while any service runs. Stop all leaves the engine
  // itself running, so the switch never names it as a separate thing to start.
  const running = status?.services.some((service) => service.state === 'running') ?? false;
  const toggleEngine = (on: boolean) => {
    run(() => (on ? bridge.startAll() : bridge.stopAll())).catch((reason: unknown) =>
      toast.show({ kind: 'danger', text: mapError(reason).text }),
    );
  };
  // After a package upgrade: the engine restarts with the services the user last left running, or
  // this window hands over to the new app (which then shows the engine banner if needed).
  const restartEngine = () => {
    run(() => bridge.restartEngine()).catch((reason: unknown) =>
      toast.show({ kind: 'danger', text: mapError(reason).text }),
    );
  };
  const reopenApp = () => {
    run(() => bridge.reopenApp()).catch((reason: unknown) =>
      toast.show({ kind: 'danger', text: mapError(reason).text }),
    );
  };

  return (
    <div className="app-shell">
      <Sidebar
        items={navItems(catalog.listing?.updates.length ?? 0)}
        activeId={route.page}
        brand={info?.name ?? 'CK Dev'}
        top={
          <Switch
            checked={running}
            disabled={busy || status === null}
            onChange={toggleEngine}
            label="CK Dev engine"
            description={running ? 'Running' : 'Stopped'}
          />
        }
        footer={
          <>
            {isMock && (
              <p className="mock-label" role="status">
                Mock data
              </p>
            )}
            {info && <p className="muted">Version {info.version}</p>}
          </>
        }
      />
      <main className="app-content">
        <div className="app-content-inner">
          {status?.upgrade === 'engine' && (
            <Banner
              title="CK Dev was updated"
              actions={
                <Button size="sm" icon={RotateCw} loading={busy} onClick={restartEngine}>
                  Restart the engine
                </Button>
              }
            >
              <p>
                The engine still runs the previous version. Restart it to use the new one; your
                services come back.
              </p>
            </Banner>
          )}
          {status?.upgrade === 'app' && (
            <Banner
              title="CK Dev was updated"
              actions={
                <Button size="sm" icon={RotateCw} loading={busy} onClick={reopenApp}>
                  Reopen CK Dev
                </Button>
              }
            >
              <p>This window still runs the previous version. Your services keep running.</p>
            </Banner>
          )}
          {status?.boot_error && (
            <ErrorBanner
              title="Your services could not start"
              error={mapError(status.boot_error)}
              actions={
                <Button size="sm" icon={RotateCw} loading={busy} onClick={() => toggleEngine(true)}>
                  Retry
                </Button>
              }
            />
          )}
          {renderPage(route, bridge, statusState, catalog, flowStore)}
        </div>
      </main>
    </div>
  );
}

function renderPage(
  route: Route,
  bridge: Bridge,
  state: ReturnType<typeof useStatus>,
  catalog: CatalogState,
  flowStore: AddSiteFlowStore,
) {
  const servicesChanged = () => void state.refresh();
  switch (route.page) {
    case 'dashboard':
      return (
        <DashboardPage
          bridge={bridge}
          status={state.status}
          updates={catalog.listing?.updates ?? []}
        />
      );
    case 'sites':
      return route.site !== null ? (
        <SiteDetailsPage
          key={route.site}
          bridge={bridge}
          slug={route.site}
          onServicesChanged={servicesChanged}
        />
      ) : (
        <SitesPage bridge={bridge} addRequested={route.add} flowStore={flowStore} />
      );
    case 'services':
      return (
        <ServicesPage bridge={bridge} status={state.status} run={state.run} busy={state.busy} />
      );
    case 'runtimes':
      return <RuntimesPage bridge={bridge} catalog={catalog} />;
    case 'logs':
      return <LogsPage key={route.log ?? ''} bridge={bridge} initialSource={route.log} />;
    case 'settings':
      return (
        <SettingsPage bridge={bridge} status={state.status} run={state.run} busy={state.busy} />
      );
  }
}

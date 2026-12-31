import { useEffect, useState } from 'react';
import type { AppInfo, AppUpdate, Bridge } from './bridge';
import { Banner, Button, ErrorBanner, Sidebar, Switch, useToast, type NavItem } from './components';
import {
  Code,
  Database,
  Globe,
  Hexagon,
  Info,
  LayoutDashboard,
  Mail,
  Package,
  RotateCw,
  Settings,
} from './components/icons';
import { pageHref, useRoute, type Route } from './nav';
import { AboutPage } from './pages/AboutPage';
import { DashboardPage } from './pages/DashboardPage';
import { DatabasePage } from './pages/DatabasePage';
import { MailPage } from './pages/MailPage';
import { NodePage } from './pages/NodePage';
import { PhpPage } from './pages/PhpPage';
import { RuntimesPage } from './pages/RuntimesPage';
import { SettingsPage } from './pages/SettingsPage';
import { SiteDetailsPage } from './pages/SiteDetailsPage';
import { SitesPage } from './pages/SitesPage';
import { UpdateNotesModal } from './pages/runtime/UpdateNotesModal';
import {
  createAddSiteFlowStore,
  useAddSiteFlow,
  type AddSiteFlowStore,
} from './state/addSiteFlowStore';
import { mapError } from './state/errorMap';
import { updateCounts, type NavGroup } from './state/runtimeGroups';
import { useAppUpdate } from './state/useAppUpdate';
import { useCatalog, type CatalogState } from './state/useCatalog';
import { useRuntimeActions, type RuntimeActions } from './state/useRuntimeActions';
import { useStatus, type StatusState } from './state/useStatus';

/** An item's update count (none at 0), read out after its name. */
function countBadge(count: number) {
  if (count === 0) return undefined;
  return (
    <>
      <span className="sidebar-count" aria-hidden="true">
        {count}
      </span>
      <span className="visually-hidden">
        , {count} {count === 1 ? 'update' : 'updates'} available
      </span>
    </>
  );
}

/**
 * The sidebar in three groups: the everyday pages, the topic pages (each counting its runtimes'
 * update notices), then the app's own pages, with a dot on About while an app update exists.
 */
function navItems(counts: Record<NavGroup, number>, appUpdate: boolean): NavItem[] {
  const dot = appUpdate ? (
    <>
      <span className="sidebar-dot" aria-hidden="true" />
      <span className="visually-hidden">, update available</span>
    </>
  ) : undefined;
  return [
    {
      id: 'dashboard',
      label: 'Dashboard',
      icon: LayoutDashboard,
      href: pageHref('dashboard'),
      section: 'main',
    },
    { id: 'sites', label: 'Sites', icon: Globe, href: pageHref('sites'), section: 'main' },
    {
      id: 'php',
      label: 'PHP',
      icon: Code,
      href: pageHref('php'),
      badge: countBadge(counts.php),
      section: 'topics',
    },
    {
      id: 'node',
      label: 'Node',
      icon: Hexagon,
      href: pageHref('node'),
      badge: countBadge(counts.node),
      section: 'topics',
    },
    {
      id: 'database',
      label: 'Database',
      icon: Database,
      href: pageHref('database'),
      badge: countBadge(counts.database),
      section: 'topics',
    },
    {
      id: 'mail',
      label: 'Mail',
      icon: Mail,
      href: pageHref('mail'),
      badge: countBadge(counts.mail),
      section: 'topics',
    },
    {
      id: 'runtimes',
      label: 'Runtimes',
      icon: Package,
      href: pageHref('runtimes'),
      badge: countBadge(counts.runtimes),
      section: 'topics',
    },
    {
      id: 'settings',
      label: 'Settings',
      icon: Settings,
      href: pageHref('settings'),
      section: 'app',
    },
    {
      id: 'about',
      label: 'About',
      icon: Info,
      href: pageHref('about'),
      badge: dot,
      section: 'app',
    },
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
  // One runtime action at a time, app-wide, so its progress survives a page change.
  const actions = useRuntimeActions(bridge, catalog, statusState);
  const appUpdate = useAppUpdate(bridge, status);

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
        items={navItems(updateCounts(catalog.listing?.updates ?? []), appUpdate !== null)}
        activeId={route.page}
        brand={info?.name ?? 'CK Dev'}
        top={
          <Switch
            checked={running}
            disabled={busy || status === null}
            onChange={toggleEngine}
            label="CK Dev engine"
            hideLabel
            description={running ? 'Running' : 'Stopped'}
          />
        }
        footer={
          isMock && (
            <p className="mock-label" role="status">
              Mock data
            </p>
          )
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
          {actions.error && <ErrorBanner error={actions.error} onDismiss={actions.clearError} />}
          {renderPage(route, {
            bridge,
            state: statusState,
            catalog,
            actions,
            flowStore,
            info,
            appUpdate,
          })}
        </div>
      </main>
      <UpdateNotesModal
        pending={actions.pending}
        onCancel={actions.cancelUpdate}
        onConfirm={actions.confirmUpdate}
      />
    </div>
  );
}

/** What App holds for its pages. */
interface PageContext {
  bridge: Bridge;
  state: StatusState;
  catalog: CatalogState;
  actions: RuntimeActions;
  flowStore: AddSiteFlowStore;
  info: AppInfo | null;
  appUpdate: AppUpdate | null;
}

function renderPage(route: Route, context: PageContext) {
  const { bridge, state, catalog, actions, flowStore, info, appUpdate } = context;
  const runtimeProps = { bridge, catalog, statusState: state, actions };
  const servicesChanged = () => void state.refresh();
  switch (route.page) {
    case 'dashboard':
      return <DashboardPage {...runtimeProps} appUpdate={appUpdate} />;
    case 'sites':
      return route.site !== null ? (
        <SiteDetailsPage
          key={route.site}
          bridge={bridge}
          slug={route.site}
          statusState={state}
          onServicesChanged={servicesChanged}
        />
      ) : (
        <SitesPage bridge={bridge} addRequested={route.add} flowStore={flowStore} />
      );
    case 'php':
      return <PhpPage {...runtimeProps} line={route.phpLine} tab={route.phpTab} />;
    case 'node':
      return <NodePage {...runtimeProps} />;
    case 'database':
      return <DatabasePage {...runtimeProps} database={route.database} tab={route.databaseTab} />;
    case 'mail':
      return <MailPage {...runtimeProps} />;
    case 'runtimes':
      return <RuntimesPage {...runtimeProps} />;
    case 'settings':
      return (
        <SettingsPage bridge={bridge} status={state.status} run={state.run} busy={state.busy} />
      );
    case 'about':
      return (
        <AboutPage
          bridge={bridge}
          info={info}
          status={state.status}
          catalog={catalog}
          appUpdate={appUpdate}
          installing={actions.busy}
        />
      );
  }
}

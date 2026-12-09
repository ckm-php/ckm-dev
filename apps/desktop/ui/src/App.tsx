import { useEffect, useState } from 'react';
import type { AppInfo, Bridge } from './bridge';
import { Button, ErrorBanner, Sidebar, Switch, useToast, type NavItem } from './components';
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
import { PlaceholderPage } from './pages/PlaceholderPage';
import { RuntimesPage } from './pages/RuntimesPage';
import { ServicesPage } from './pages/ServicesPage';
import { SiteDetailsPage } from './pages/SiteDetailsPage';
import { SitesPage } from './pages/SitesPage';
import { mapError } from './state/errorMap';
import { useStatus } from './state/useStatus';

const NAV: NavItem[] = [
  { id: 'dashboard', label: 'Dashboard', icon: LayoutDashboard, href: pageHref('dashboard') },
  { id: 'sites', label: 'Sites', icon: Globe, href: pageHref('sites') },
  { id: 'services', label: 'Services', icon: Server, href: pageHref('services') },
  { id: 'runtimes', label: 'Runtimes', icon: Package, href: pageHref('runtimes') },
  { id: 'logs', label: 'Logs', icon: ScrollText, href: pageHref('logs') },
  { id: 'settings', label: 'Settings', icon: Settings, href: pageHref('settings') },
];

interface AppProps {
  bridge: Bridge;
  isMock: boolean;
}

export function App({ bridge, isMock }: AppProps) {
  const route = useRoute();
  const statusState = useStatus(bridge);
  const { status, run, busy } = statusState;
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

  return (
    <div className="app-shell">
      <Sidebar
        items={NAV}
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
          {renderPage(route, bridge, statusState)}
        </div>
      </main>
    </div>
  );
}

function renderPage(route: Route, bridge: Bridge, state: ReturnType<typeof useStatus>) {
  const servicesChanged = () => void state.refresh();
  switch (route.page) {
    case 'dashboard':
      return <DashboardPage bridge={bridge} status={state.status} />;
    case 'sites':
      return route.site !== null ? (
        <SiteDetailsPage
          key={route.site}
          bridge={bridge}
          slug={route.site}
          onServicesChanged={servicesChanged}
        />
      ) : (
        <SitesPage bridge={bridge} addRequested={route.add} onServicesChanged={servicesChanged} />
      );
    case 'services':
      return (
        <ServicesPage bridge={bridge} status={state.status} run={state.run} busy={state.busy} />
      );
    case 'runtimes':
      return <RuntimesPage bridge={bridge} />;
    case 'logs':
      return (
        <PlaceholderPage
          title="Logs"
          icon={ScrollText}
          hint="A viewer for service logs will live here."
        />
      );
    case 'settings':
      return <PlaceholderPage title="Settings" icon={Settings} hint="Settings will live here." />;
  }
}

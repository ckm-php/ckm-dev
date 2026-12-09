import { useEffect, useState } from 'react';
import type { AppUpdate, Bridge, CatalogUpdate, InstalledInfo, StatusInfo } from '../bridge';
import {
  Banner,
  Button,
  Card,
  EmptyState,
  ListRow,
  PageHeader,
  StatusPill,
  useToast,
} from '../components';
import {
  ChevronRight,
  CircleArrowUp,
  Globe,
  Package,
  Plus,
  Power,
  Server,
} from '../components/icons';
import { ADD_SITE_HREF, pageHref } from '../nav';
import { mapError } from '../state/errorMap';
import { productOf } from '../state/runtimeGroups';
import { toStatus } from '../state/serviceStatus';
import { updateLabel, versionText } from '../state/versionText';

/** `PHP 8.5.12 → 8.5.13`, or `Nginx 1.30.8: Update (rebuild 2)` when only our build changed. */
function updateLine(update: CatalogUpdate): string {
  return update.kind === 'rebuild'
    ? `${productOf(update.name)} ${versionText(update.installed)}: ${updateLabel(update)}`
    : `${productOf(update.name)} ${versionText(update.installed)} → ${versionText(update.newest)}`;
}

function go(href: string) {
  window.location.hash = href;
}

interface Overview {
  installed: InstalledInfo[];
  sites: number;
}

interface DashboardProps {
  bridge: Bridge;
  status: StatusInfo | null;
  /** The shared catalog state's update notices. */
  updates: CatalogUpdate[];
}

export function DashboardPage({ bridge, status, updates }: DashboardProps) {
  const [overview, setOverview] = useState<Overview | null>(null);
  /** The app's own update notice (D33); null until the start's check found a newer release. */
  const [notice, setNotice] = useState<AppUpdate | null>(null);
  const toast = useToast();

  // The app's one version check runs at start and may finish after this page opened, so the
  // notice is read again with each status poll until there is one.
  useEffect(() => {
    if (notice !== null) return;
    let active = true;
    bridge.appUpdate().then(
      (next) => {
        if (active && next !== null) setNotice(next);
      },
      () => undefined,
    );
    return () => {
      active = false;
    };
  }, [bridge, status, notice]);

  const openRelease = () => {
    bridge
      .openAppUpdate()
      .catch((reason: unknown) => toast.show({ kind: 'danger', text: mapError(reason).text }));
  };
  const noticeBanner = notice && (
    <Banner
      title={`CK Dev ${notice.version} is available`}
      actions={
        <Button size="sm" icon={CircleArrowUp} onClick={openRelease}>
          View the release
        </Button>
      }
    >
      <p>Download the new package from the release page and install it over this one.</p>
    </Banner>
  );

  useEffect(() => {
    let active = true;
    Promise.all([
      bridge.installed().catch(() => [] as InstalledInfo[]),
      bridge.sites().then(
        (s) => s.length,
        () => 0,
      ),
    ]).then(([installed, sites]) => {
      if (active) setOverview({ installed, sites });
    });
    return () => {
      active = false;
    };
  }, [bridge]);

  const engine = status?.supervisor;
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
        <Button variant="primary" icon={Plus} onClick={() => go(ADD_SITE_HREF)}>
          Add site
        </Button>
      }
    />
  );

  if (overview && overview.installed.length === 0) {
    return (
      <>
        {header}
        {noticeBanner}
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
      {noticeBanner}
      <Card title="Services" actions={<a href={pageHref('runtimes')}>Manage</a>} flush>
        <ul className="list">
          {status === null && <ListRow title="Loading…" />}
          {status && status.services.length === 0 && (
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
          {status?.services.map((service) => (
            <ListRow
              key={service.id}
              icon={Server}
              title={service.id}
              subtitle={`Port ${service.port}`}
              trailing={<StatusPill status={toStatus(service.state)} />}
            />
          ))}
        </ul>
      </Card>
      <Card title="Overview" flush>
        <div className="list">
          <a className="list-row" href={pageHref('sites')}>
            <span className="list-row-icon">
              <Globe size={18} aria-hidden="true" />
            </span>
            <span className="list-row-text">
              <span className="list-row-title">Sites</span>
              <span className="list-row-subtitle">Projects served at name.test</span>
            </span>
            <span className="list-row-value">
              {overview === null
                ? '…'
                : `${overview.sites} ${overview.sites === 1 ? 'site' : 'sites'}`}
            </span>
            <ChevronRight size={16} className="list-row-chevron" aria-hidden="true" />
          </a>
          <a className="list-row" href={pageHref('runtimes')}>
            <span className="list-row-icon">
              <Package size={18} aria-hidden="true" />
            </span>
            <span className="list-row-text">
              <span className="list-row-title">Runtimes</span>
              <span className="list-row-subtitle">
                {updates.length === 0
                  ? 'Everything is up to date.'
                  : updates.map(updateLine).join(', ')}
              </span>
            </span>
            {updates.length > 0 && (
              <span className="badge">
                {updates.length} {updates.length === 1 ? 'update' : 'updates'}
              </span>
            )}
            <ChevronRight size={16} className="list-row-chevron" aria-hidden="true" />
          </a>
        </div>
      </Card>
    </>
  );
}

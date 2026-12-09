import { useEffect, useState } from 'react';
import type { Bridge, CatalogUpdate, InstalledInfo, StatusInfo } from '../bridge';
import { Button, Card, EmptyState, ListRow, PageHeader, StatusPill } from '../components';
import { ChevronRight, Globe, Package, Plus, Power, Server } from '../components/icons';
import { ADD_SITE_HREF, pageHref } from '../nav';
import { toStatus } from '../state/serviceStatus';

function go(href: string) {
  window.location.hash = href;
}

interface Overview {
  installed: InstalledInfo[];
  sites: number;
  updates: CatalogUpdate[];
}

export function DashboardPage({ bridge, status }: { bridge: Bridge; status: StatusInfo | null }) {
  const [overview, setOverview] = useState<Overview | null>(null);

  useEffect(() => {
    let active = true;
    Promise.all([
      bridge.installed().catch(() => [] as InstalledInfo[]),
      bridge.sites().then(
        (s) => s.length,
        () => 0,
      ),
      bridge.catalog().then(
        (c) => c?.updates ?? [],
        () => [] as CatalogUpdate[],
      ),
    ]).then(([installed, sites, updates]) => {
      if (active) setOverview({ installed, sites, updates });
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
        <EmptyState
          icon={Globe}
          title="Add your first site"
          hint="Choose a project folder. CK Dev installs PHP and Nginx for it and serves it at name.test."
          action={
            <Button variant="primary" icon={Plus} onClick={() => go(ADD_SITE_HREF)}>
              Add site
            </Button>
          }
        />
      </>
    );
  }

  const updates = overview?.updates ?? [];

  return (
    <>
      {header}
      <Card title="Services" actions={<a href={pageHref('services')}>Manage</a>} flush>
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
                  : updates.map((u) => `${u.name} ${u.installed} → ${u.newest}`).join(', ')}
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

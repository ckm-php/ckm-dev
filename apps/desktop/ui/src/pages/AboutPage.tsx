import { useEffect, useState } from 'react';
import type { AppInfo, AppUpdate, Bridge, PathsInfo, StatusInfo } from '../bridge';
import { Button, Card, ListRow, PageHeader, useToast } from '../components';
import { BookOpen, FileText, FolderOpen, Scale } from '../components/icons';
import { catalogAgeText } from '../operation';
import { displayVersion } from '../state/appUpdateView';
import { mapError } from '../state/errorMap';
import { runtimeSlots } from '../state/runtimeGroups';
import type { CatalogState } from '../state/useCatalog';
import { versionText } from '../state/versionText';
import '../styles/about.css';
import { RemoveFromComputer } from './about/RemoveFromComputer';
import { UpdateCard } from './about/UpdateCard';

interface AboutPageProps {
  bridge: Bridge;
  info: AppInfo | null;
  status: StatusInfo | null;
  catalog: CatalogState;
  /** The app's own update; null while there is none. */
  appUpdate: AppUpdate | null;
  /** A runtime install or update runs. */
  installing?: boolean;
}

/**
 * The app itself: its version and update, build details, licences with the third-party notices,
 * docs and "Remove CK Dev from this computer".
 */
export function AboutPage({
  bridge,
  info,
  status,
  catalog,
  appUpdate,
  installing = false,
}: AboutPageProps) {
  const toast = useToast();
  const [paths, setPaths] = useState<PathsInfo | null>(null);
  useEffect(() => {
    let active = true;
    bridge.paths().then(
      (found) => {
        if (active) setPaths(found);
      },
      () => undefined,
    );
    return () => {
      active = false;
    };
  }, [bridge]);

  const failed = (reason: unknown) => toast.show({ kind: 'danger', text: mapError(reason).text });
  const { listing } = catalog;
  const installed = runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []).filter(
    (slot) => slot.current !== null,
  );

  return (
    <>
      <PageHeader
        title="About"
        subtitle={info ? `${info.name} ${displayVersion(info.version)}` : 'Loading…'}
      />
      <UpdateCard
        bridge={bridge}
        appUpdate={appUpdate}
        catalog={catalog}
        version={info?.version ?? null}
        installing={installing}
      />
      <Card title="Details" aria-label="Details">
        <dl className="runtime-facts">
          <dt>Version</dt>
          <dd>{info ? displayVersion(info.version) : '—'}</dd>
          <dt>Build</dt>
          <dd>{paths?.build ?? '—'}</dd>
          <dt>Engine</dt>
          <dd>{status?.supervisor ? displayVersion(status.supervisor.version) : 'Not running'}</dd>
          <dt>Catalog</dt>
          <dd>
            {listing ? `Sequence ${listing.sequence}, ${catalogAgeText(listing.age_seconds)}` : '—'}
          </dd>
          <dt>Data folder</dt>
          <dd className="about-path">
            <span className="mono">{paths?.data ?? '—'}</span>
            <Button
              size="sm"
              icon={FolderOpen}
              disabled={paths === null}
              onClick={() => void bridge.openDataFolder().catch(failed)}
            >
              Open
            </Button>
          </dd>
        </dl>
      </Card>
      <Card title="Licences" aria-label="Licences" flush>
        <ul className="list">
          <ListRow icon={Scale} title="CK Dev" subtitle="MIT licence" />
          <ListRow
            icon={FileText}
            title="Third-party notices"
            subtitle="Every library CK Dev ships, with its licence"
            trailing={
              <Button
                size="sm"
                icon={FileText}
                onClick={() => void bridge.openNotices().catch(failed)}
              >
                Open
              </Button>
            }
          />
          {installed.map(
            ({ slot, title, current }) =>
              current && (
                <ListRow
                  key={slot}
                  icon={Scale}
                  title={`${title} ${versionText(current.version)}`}
                  subtitle={current.license}
                />
              ),
          )}
        </ul>
      </Card>
      <Card title="Docs" aria-label="Docs" flush>
        <ul className="list">
          <ListRow icon={BookOpen} title="Documentation" subtitle="Coming soon" />
        </ul>
      </Card>
      <RemoveFromComputer bridge={bridge} />
    </>
  );
}

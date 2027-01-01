import { useState } from 'react';
import type { AppUpdate, Bridge } from '../../bridge';
import { errorMessage } from '../../bridge/errors';
import { Banner, Button, Card, ListRow, Progress, useToast } from '../../components';
import {
  CircleArrowUp,
  CircleCheck,
  CircleExclamationPoint,
  ExternalLink,
  RotateCw,
} from '../../components/icons';
import { appUpdateView } from '../../state/appUpdateView';
import { mapError } from '../../state/errorMap';
import type { CatalogState } from '../../state/useCatalog';

interface UpdateCardProps {
  bridge: Bridge;
  appUpdate: AppUpdate | null;
  catalog: CatalogState;
  version: string | null;
  /** The check waits. */
  installing: boolean;
}

/** Renders from App's state, so it survives page changes. */
export function UpdateCard({ bridge, appUpdate, catalog, version, installing }: UpdateCardProps) {
  const toast = useToast();
  // Waiting for other engine actions.
  const [starting, setStarting] = useState(false);
  const view = appUpdateView(appUpdate, {
    version,
    checkedAt: catalog.checkedAt,
    error: catalog.checkError?.text ?? null,
  });

  const failed = (reason: unknown) => toast.show({ kind: 'danger', text: mapError(reason).text });

  const install = () => {
    setStarting(true);
    bridge
      .installAppUpdate()
      .catch(async (reason: unknown) => {
        // Only a refusal before the start needs a toast; later failures show in the card.
        const now = await bridge.appUpdate().catch(() => null);
        if (now?.error !== errorMessage(reason)) failed(reason);
      })
      .finally(() => setStarting(false));
  };

  const check = () => {
    catalog.refresh().catch((reason: unknown) => {
      // Without an offer the card shows it itself.
      if (appUpdate !== null) failed(reason);
    });
  };

  const icon = view.error
    ? CircleExclamationPoint
    : appUpdate !== null
      ? CircleArrowUp
      : catalog.checkedAt === null
        ? RotateCw
        : CircleCheck;

  return (
    <Card
      title="Update"
      aria-label="App update"
      flush
      actions={
        <Button
          size="sm"
          icon={RotateCw}
          loading={catalog.refreshing}
          disabled={installing || starting || view.working}
          onClick={check}
        >
          Check for updates
        </Button>
      }
    >
      <ul className="list update-list">
        <ListRow
          icon={icon}
          title={view.title}
          subtitle={view.detail}
          trailing={
            (view.install !== null || view.releasePage) && (
              <>
                {view.releasePage && (
                  <Button
                    size="sm"
                    variant={view.install === null ? 'primary' : 'secondary'}
                    icon={ExternalLink}
                    onClick={() => void bridge.openAppUpdate().catch(failed)}
                  >
                    View the release
                  </Button>
                )}
                {view.install !== null && (
                  <Button
                    size="sm"
                    variant="primary"
                    icon={CircleArrowUp}
                    loading={starting}
                    onClick={install}
                  >
                    {view.install}
                  </Button>
                )}
              </>
            )
          }
        />
      </ul>
      {view.working && (
        <div className="update-section">
          <Progress label={view.title} />
        </div>
      )}
      {view.error && (
        <div className="update-section">
          <Banner kind={appUpdate?.phase === 'installed' ? 'warning' : 'danger'}>
            <p className="update-error">{view.error}</p>
          </Banner>
        </div>
      )}
      {view.notes && appUpdate && (
        <section className="update-section" aria-label="Release notes">
          <h3 className="runtime-section-title">What&apos;s new in {appUpdate.version}</h3>
          <p className="runtime-notes-text">{view.notes}</p>
        </section>
      )}
    </Card>
  );
}

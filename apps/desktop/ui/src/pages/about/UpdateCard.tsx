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
import { appUpdateView, displayVersion } from '../../state/appUpdateView';
import { mapError } from '../../state/errorMap';
import type { CatalogState } from '../../state/useCatalog';

interface UpdateCardProps {
  bridge: Bridge;
  /** The app's own update with its phase; null while there is none. */
  appUpdate: AppUpdate | null;
  catalog: CatalogState;
  /** The running version; null until the app info arrives. */
  version: string | null;
  /** A runtime install or update runs, so the check waits. */
  installing: boolean;
}

/**
 * The app's own update on About: the offer with its notes and each install phase as the app core
 * reports it, or the result of the last check with "Check for updates". The card renders from
 * what App holds, so it shows the same after the page is left and opened again.
 */
export function UpdateCard({ bridge, appUpdate, catalog, version, installing }: UpdateCardProps) {
  const toast = useToast();
  // Between the click and the first phase: the install waits for the engine's other actions.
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
        // A stop after the start shows this very reason in the card; a refusal before it (no
        // offer, already running) leaves the card as it was, even with an older error, so only
        // that one is a toast.
        const now = await bridge.appUpdate().catch(() => null);
        if (now?.error !== errorMessage(reason)) failed(reason);
      })
      .finally(() => setStarting(false));
  };

  const check = () => {
    catalog.refresh().catch((reason: unknown) => {
      // Without an offer the card shows the failure itself.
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
          <h3 className="runtime-section-title">
            What&apos;s new in {displayVersion(appUpdate.version)}
          </h3>
          <p className="runtime-notes-text">{view.notes}</p>
        </section>
      )}
    </Card>
  );
}

import { useEffect, useState } from 'react';
import type { NodeManager } from '../bridge';
import { Button, Card, EmptyState, ListRow, PageHeader } from '../components';
import { Hexagon, Trash } from '../components/icons';
import { groupSlots, runtimeSlots } from '../state/runtimeGroups';
import { nodeManagerNote } from '../state/terminalCommandsView';
import { versionText } from '../state/versionText';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/topic.css';

/**
 * Node: one row per major the catalog offers, newest first, with Install, Update and Uninstall,
 * then where the commands take their version from. No service runs, so there are no controls.
 */
export function NodePage({ bridge, catalog, actions }: RuntimePageProps) {
  const [managers, setManagers] = useState<NodeManager[]>([]);
  useEffect(() => {
    bridge
      .nodeManagers()
      .then(setManagers, (reason: unknown) => console.error('node_managers failed', reason));
  }, [bridge]);

  const { listing, loading } = catalog;
  const majors = groupSlots(runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []), 'node');
  const managerNote = nodeManagerNote(managers);

  return (
    <>
      <PageHeader title="Node" subtitle="Each project can use its own Node version." />
      {listing === null && (
        <p className="muted" role="status">
          {loading ? 'Loading the catalog…' : 'No catalog is cached yet.'}
        </p>
      )}
      {listing !== null && majors.length === 0 && (
        <EmptyState
          icon={Hexagon}
          title="No Node for this computer yet"
          hint="Refresh the catalog on the Runtimes page to see the versions."
        />
      )}
      {majors.length > 0 && (
        <>
          <Card title="Versions" aria-label="Versions" flush>
            <ul className="list">
              {majors.map((slot) => {
                const { current, newest } = slot;
                return (
                  <ListRow
                    key={slot.slot}
                    icon={Hexagon}
                    title={slot.title}
                    subtitle={versionText((current ?? newest).version)}
                    trailing={
                      <>
                        <SlotActions slot={slot} actions={actions} variant="secondary" />
                        {current !== null && actions.active?.slot !== slot.slot && (
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={Trash}
                            aria-label={`Uninstall ${slot.title}`}
                            disabled={actions.busy}
                            onClick={() => void actions.uninstall(slot, current)}
                          >
                            Uninstall
                          </Button>
                        )}
                      </>
                    }
                  />
                );
              })}
            </ul>
          </Card>
          <p className="topic-note">
            In a terminal, <span className="mono">node</span>, <span className="mono">npm</span>,{' '}
            <span className="mono">npx</span> and <span className="mono">corepack</span> use the
            version in the project’s <span className="mono">.nvmrc</span> or{' '}
            <span className="mono">.node-version</span>, else the site’s Node version, else your
            computer’s own Node, else the newest one here.
          </p>
          {managerNote && <p className="topic-note">{managerNote}</p>}
        </>
      )}
    </>
  );
}

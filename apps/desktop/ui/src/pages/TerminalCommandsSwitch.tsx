import { useCallback, useEffect, useState } from 'react';
import type { Bridge, NodeManager, TerminalCommandsStatus } from '../bridge';
import { ErrorBanner, Switch, useToast } from '../components';
import { mapError, type MappedError } from '../state/errorMap';
import { terminalCommandsView } from '../state/terminalCommandsView';

/** The tools by their own names, with what was left alone or stands in their way. */
export function TerminalCommandsSwitch({ bridge }: { bridge: Bridge }) {
  const toast = useToast();
  const [status, setStatus] = useState<TerminalCommandsStatus | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [busy, setBusy] = useState(false);
  const [managers, setManagers] = useState<NodeManager[]>([]);

  const read = useCallback(() => bridge.terminalCommandsStatus().then(setStatus), [bridge]);

  useEffect(() => {
    read().catch((reason: unknown) => setError(mapError(reason)));
  }, [read]);

  useEffect(() => {
    bridge
      .nodeManagers()
      .then(setManagers, (reason: unknown) => console.error('node_managers failed', reason));
  }, [bridge]);

  const change = (on: boolean) => {
    setBusy(true);
    bridge
      .terminalCommandsSet(on)
      .then(setStatus, (reason: unknown) => {
        toast.show({ kind: 'danger', text: mapError(reason).text });
        // The switch may be stored, and some commands written, before one fails.
        return read();
      })
      .catch((reason: unknown) => setError(mapError(reason)))
      .finally(() => setBusy(false));
  };

  const view = status ? terminalCommandsView(status, managers) : null;

  return (
    <div>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      <Switch
        label="Terminal commands"
        description="php, composer, node, npm, mysql, psql and the other tools work by name in any terminal, on each site's PHP and Node versions."
        checked={view?.on ?? false}
        disabled={!view || busy}
        onChange={change}
      />
      {view && view.notes.length > 0 && (
        <ul className="settings-notes">
          {view.notes.map((note) => (
            <li key={note}>{note}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

import { useCallback, useEffect, useState } from 'react';
import type { Bridge, ShimsStatus } from '../bridge';
import { ErrorBanner, Switch, useToast } from '../components';
import { mapError, type MappedError } from '../state/errorMap';
import { shimsView } from '../state/shimsView';

/** The opt-in `php` and `composer` commands, with what was left alone or stands in their way. */
export function ShimsSwitch({ bridge }: { bridge: Bridge }) {
  const toast = useToast();
  const [status, setStatus] = useState<ShimsStatus | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [busy, setBusy] = useState(false);

  const read = useCallback(() => bridge.shimsStatus().then(setStatus), [bridge]);

  useEffect(() => {
    read().catch((reason: unknown) => setError(mapError(reason)));
  }, [read]);

  const change = (on: boolean) => {
    setBusy(true);
    (on ? bridge.shimsEnable() : bridge.shimsDisable())
      .then(setStatus, (reason: unknown) => {
        toast.show({ kind: 'danger', text: mapError(reason).text });
        // One command may be written before the other fails.
        return read();
      })
      .catch((reason: unknown) => setError(mapError(reason)))
      .finally(() => setBusy(false));
  };

  const view = status ? shimsView(status) : null;

  return (
    <div>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      <Switch
        label="php and composer commands"
        description="Adds php and composer to ~/.local/bin. They use the site's PHP version, or the newest installed."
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

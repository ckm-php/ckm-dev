import { useRef, useState } from 'react';
import type { Bridge, UninstallResult } from '../../bridge';
import { Banner, Button, Card, ErrorBanner, useConfirm } from '../../components';
import { Power, Trash } from '../../components/icons';
import { mapError, type MappedError } from '../../state/errorMap';

/**
 * The package removal that finishes the job (`ck_core::uninstall::REMOVE_PACKAGE_COMMAND`); it
 * needs the system password.
 */
const REMOVE_PACKAGE_COMMAND = 'sudo apt remove ck-dev';

/**
 * "Remove CK Dev from this computer": the user-level half of the uninstall (no system prompt).
 * It stops the engine, takes the local CA out of the browser stores, removes start at login and
 * the terminal commands, and with the box ticked deletes the data folder. Then it shows the package command and quits.
 */
export function RemoveFromComputer({ bridge }: { bridge: Bridge }) {
  const confirm = useConfirm();
  const purge = useRef(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<UninstallResult | null>(null);
  const [error, setError] = useState<MappedError | null>(null);

  const remove = async () => {
    purge.current = false;
    const ok = await confirm({
      title: 'Remove CK Dev from this computer?',
      message: (
        <RemoveChoice
          onChange={(on) => {
            purge.current = on;
          }}
        />
      ),
      confirmLabel: 'Remove',
      destructive: true,
    });
    if (!ok) return;
    setBusy(true);
    setError(null);
    try {
      setResult(await bridge.removeFromComputer(purge.current));
    } catch (reason: unknown) {
      setError(mapError(reason));
    } finally {
      setBusy(false);
    }
  };

  const quit = () => {
    bridge.quitApp().catch((reason: unknown) => setError(mapError(reason)));
  };

  return (
    <Card
      title="Remove CK Dev from this computer"
      aria-label="Remove CK Dev from this computer"
      actions={
        result === null && (
          <Button
            size="sm"
            variant="danger"
            icon={Trash}
            disabled={busy}
            loading={busy}
            onClick={() => void remove()}
          >
            Remove CK Dev…
          </Button>
        )
      }
    >
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {result === null ? (
        <p className="muted">
          Stops the engine, removes the local CA from your browsers, turns off start at login and
          takes the terminal commands (php, composer, mysql and the others) out of ~/.local/bin.
          Your site folders are never touched. {REMOVE_PACKAGE_COMMAND} on its own leaves those
          commands in place: they keep running CK Dev&apos;s runtimes until the data folder is
          deleted, then hand over to your system&apos;s own tools.
        </p>
      ) : (
        <Banner
          kind={result.problems.length > 0 ? 'warning' : 'info'}
          title="One step is left: remove the package"
          actions={
            <Button variant="primary" icon={Power} onClick={quit}>
              Quit CK Dev
            </Button>
          }
        >
          <p>
            Run this in a terminal. It stops every user&apos;s engine and removes the .test lines
            from the hosts file and the CA from the system store:
          </p>
          <p>
            <code className="mono settings-path">{REMOVE_PACKAGE_COMMAND}</code>
          </p>
          <p>
            {result.data_removed
              ? 'The data folder, with its databases and installed runtimes, was deleted.'
              : 'The data folder was kept.'}
          </p>
          {result.problems.length > 0 && (
            <ul>
              {result.problems.map((problem) => (
                <li key={problem}>Not done: {problem}</li>
              ))}
            </ul>
          )}
        </Banner>
      )}
    </Card>
  );
}

/**
 * The confirmation's body: what goes, and the choice to delete the data folder too (off at first).
 * The caller keeps the choice and reads it after the dialog closes.
 */
function RemoveChoice({ onChange }: { onChange: (purge: boolean) => void }) {
  const [checked, setChecked] = useState(false);
  return (
    <>
      <p>
        The engine stops, the local CA leaves your browsers&apos; stores, start at login is turned
        off and the terminal commands leave ~/.local/bin. No system prompt is needed for this part.
      </p>
      <label className="field field-check">
        <input
          type="checkbox"
          checked={checked}
          onChange={(event) => {
            onChange(event.target.checked);
            setChecked(event.target.checked);
          }}
        />
        Also delete the data folder: every database and installed runtime goes with it
      </label>
      <p>Your site folders are never touched.</p>
    </>
  );
}

import { useState } from 'react';
import type { Bridge, PasswordStatus } from '../../bridge';
import { Banner, Button, ErrorBanner, useConfirm, useToast } from '../../components';
import { Copy } from '../../components/icons';
import {
  PASSWORD_COPY,
  changePassword,
  passwordCalls,
  type PasswordDatabase,
} from '../../state/databasePassword';
import { mapError, type MappedError } from '../../state/errorMap';
import type { StatusState } from '../../state/useStatus';

/** The core's rule: 8 to 128 printable ASCII characters, no space. */
const PASSWORD = /^[!-~]{8,128}$/;

interface DatabasePasswordTabProps {
  bridge: Bridge;
  database: PasswordDatabase;
  /** Null until the page's read answers. */
  status: PasswordStatus | null;
  /** Why that read failed. */
  readError: MappedError | null;
  /** Called with the new choice after a change. */
  onChange: (status: PasswordStatus) => void;
  /** A change goes to the running server. */
  running: boolean;
  run: StatusState['run'];
  busy: boolean;
}

/**
 * A database's password for 127.0.0.1: set, or removed again. CK Dev does not keep it, so a
 * generated one stays on screen, with Copy, until the tab is left.
 */
export function DatabasePasswordTab({
  bridge,
  database,
  status,
  readError,
  onChange,
  running,
  run,
  busy,
}: DatabasePasswordTabProps) {
  const text = PASSWORD_COPY[database];
  const calls = passwordCalls(bridge, database);
  const toast = useToast();
  const confirm = useConfirm();
  const [draft, setDraft] = useState('');
  const [generated, setGenerated] = useState(false);
  /** A generated password that is now set, to copy this once. */
  const [kept, setKept] = useState<string | null>(null);
  const [error, setError] = useState<MappedError | null>(null);

  if (status === null) {
    return readError ? (
      <ErrorBanner error={readError} />
    ) : (
      <p className="muted" role="status">
        Loading…
      </p>
    );
  }
  if (status.unavailable !== null) {
    return (
      <Banner kind="warning" title="A password cannot be set on this computer">
        <p>{status.unavailable}</p>
      </Banner>
    );
  }

  const copy = async (password: string) => {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(password);
      toast.show({ kind: 'success', text: 'Copied the password.' });
    } catch {
      toast.show({ kind: 'warning', text: 'Could not copy. Select the password instead.' });
    }
  };

  const change = (action: () => Promise<PasswordStatus>, done: () => void) => {
    setError(null);
    void changePassword({
      run,
      action,
      read: calls.status,
      onChange,
      onDone: done,
      onError: (reason) => setError(mapError(reason)),
    });
  };

  const generate = () => {
    setError(null);
    bridge.postgresqlPasswordGenerate().then(
      (password) => {
        setDraft(password);
        setGenerated(true);
        setKept(null);
      },
      (reason: unknown) => setError(mapError(reason)),
    );
  };

  const set = async () => {
    const ok = await confirm({
      title: `Set ${text.name}’s password?`,
      message: text.setMessage,
      confirmLabel: 'Set password',
    });
    if (!ok) return;
    change(
      () => calls.set(draft),
      () => {
        setKept(generated ? draft : null);
        setDraft('');
        setGenerated(false);
        toast.show({ kind: 'success', text: 'The password is set. Put it in your sites’ .env.' });
      },
    );
  };

  const remove = async () => {
    const ok = await confirm({
      title: `Remove ${text.name}’s password?`,
      message: text.removeMessage,
      confirmLabel: 'Remove password',
      destructive: true,
    });
    if (!ok) return;
    change(
      () => calls.clear(),
      () => {
        setKept(null);
        toast.show({ kind: 'success', text: 'The password is removed.' });
      },
    );
  };

  const valid = PASSWORD.test(draft);

  return (
    <>
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}
      {kept !== null && (
        <Banner
          kind="info"
          title="Copy your password now"
          actions={
            <Button size="sm" icon={Copy} onClick={() => void copy(kept)}>
              Copy
            </Button>
          }
          onDismiss={() => setKept(null)}
        >
          <p className="mono">{kept}</p>
          <p>CK Dev does not store it.</p>
        </Banner>
      )}
      <form
        aria-label={`${text.name} password`}
        onSubmit={(event) => {
          event.preventDefault();
          if (valid && running && !busy) void set();
        }}
      >
        <p className="topic-note">
          {status.password ? text.asks : text.asksNothing} CK Dev does not store it: set a new one
          if you forget it.
        </p>
        {text.notes.map((note) => (
          <p key={note} className="topic-note">
            {note}
          </p>
        ))}
        <div className="form-grid">
          <label className="field field-wide">
            New password
            <span className="input-with-button">
              <input
                className="input"
                type={generated ? 'text' : 'password'}
                value={draft}
                onChange={(event) => {
                  setDraft(event.target.value);
                  setGenerated(false);
                }}
                autoComplete="new-password"
                spellCheck={false}
              />
              <Button disabled={busy} onClick={generate}>
                Generate
              </Button>
              {generated && (
                <Button icon={Copy} onClick={() => void copy(draft)}>
                  Copy
                </Button>
              )}
            </span>
            <span className="field-hint">
              8 to 128 letters, digits and symbols, with no spaces.
            </span>
          </label>
        </div>
        <div className="form-actions">
          <Button type="submit" variant="primary" disabled={!valid || !running || busy}>
            Set password
          </Button>
          {status.password && (
            <Button disabled={!running || busy} onClick={() => void remove()}>
              Remove password
            </Button>
          )}
        </div>
        {!running && <p className="form-note">Start {text.name} to change its password.</p>}
      </form>
    </>
  );
}

import { useEffect, useState, type ReactNode } from 'react';
import type { Bridge, ConfigId } from '../../bridge';
import { Button, EmptyState, ErrorBanner, useToast } from '../../components';
import { Copy } from '../../components/icons';
import { mapError, type MappedError } from '../../state/errorMap';
import { Loading } from './fields';

/** The configs a runtime's viewer offers; never phpMyAdmin's (it holds the cookie key). */
function configChoices(name: string, line: string | null): { id: ConfigId; label: string }[] {
  switch (name) {
    case 'php':
      return line === null
        ? []
        : [
            { id: `php-ini:${line}`, label: 'php.ini' },
            { id: `php-fpm:${line}`, label: 'FPM pool' },
          ];
    case 'nginx':
      return [{ id: 'nginx', label: 'nginx.conf' }];
    case 'mysql':
      return [{ id: 'mysql', label: 'mysql.cnf' }];
    case 'postgresql':
      return [
        { id: 'postgresql', label: 'postgresql.conf' },
        { id: 'postgresql-hba', label: 'pg_hba.conf' },
      ];
    case 'valkey':
      return [{ id: 'valkey', label: 'valkey.conf' }];
    default:
      return [];
  }
}

interface ConfigTabProps {
  bridge: Bridge;
  /** `php`, `nginx`, `mysql`, `postgresql` or `valkey`. */
  name: string;
  /** The PHP line (`8.5`); null for every other runtime. */
  line: string | null;
}

/** The generated config files, read-only; PHP picks between its ini and its FPM pool. */
export function ConfigTab({ bridge, name, line }: ConfigTabProps) {
  const choices = configChoices(name, line);
  const [id, setId] = useState<ConfigId | null>(choices[0]?.id ?? null);
  if (id === null) return null;
  const picker =
    choices.length > 1 ? (
      <label className="config-picker">
        <span>File</span>
        <select
          className="input input-sm"
          value={id}
          onChange={(event) => setId(event.target.value as ConfigId)}
        >
          {choices.map((choice) => (
            <option key={choice.id} value={choice.id}>
              {choice.label}
            </option>
          ))}
        </select>
      </label>
    ) : null;
  const label = choices.find((choice) => choice.id === id)?.label ?? id;
  // Keyed, so each file starts from "Loading…" with no text of the one before.
  return (
    <ConfigText
      key={id}
      bridge={bridge}
      id={id}
      label={label}
      picker={picker}
      fromSettings={HAS_SETTINGS.has(name)}
    />
  );
}

/** The runtimes whose generated files follow a settings form; the others' are fixed. */
const HAS_SETTINGS = new Set(['php', 'nginx', 'mysql']);

interface ConfigTextProps {
  bridge: Bridge;
  id: ConfigId;
  label: string;
  picker: ReactNode;
  fromSettings: boolean;
}

function ConfigText({ bridge, id, label, picker, fromSettings }: ConfigTextProps) {
  const toast = useToast();
  // Undefined while loading; null when the file is not generated yet.
  const [text, setText] = useState<string | null | undefined>(undefined);
  const [error, setError] = useState<MappedError | null>(null);

  useEffect(() => {
    let live = true;
    bridge.configView(id).then(
      (config) => live && setText(config.text),
      (reason: unknown) => live && setError(mapError(reason)),
    );
    return () => {
      live = false;
    };
  }, [bridge, id]);

  const copy = async () => {
    if (!text) return;
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(text);
      toast.show({ kind: 'success', text: `Copied ${label}.` });
    } catch {
      toast.show({ kind: 'warning', text: 'Could not copy. Select the text and copy it instead.' });
    }
  };

  return (
    <>
      <div className="config-toolbar">
        {picker}
        <Button size="sm" icon={Copy} disabled={!text} onClick={() => void copy()}>
          Copy
        </Button>
      </div>
      {error && <ErrorBanner error={error} />}
      {!error && text === undefined && <Loading />}
      {!error && text === null && (
        <EmptyState
          title="Not generated yet"
          hint="CK Dev writes this file the next time the engine starts with this runtime."
        />
      )}
      {!error && typeof text === 'string' && (
        <pre className="config-text" tabIndex={0} aria-label={`${label}, read-only`}>
          {text}
        </pre>
      )}
      <p className="form-note">
        {fromSettings
          ? 'Read-only: CK Dev writes this file from the settings each time the engine starts.'
          : 'Read-only: CK Dev writes this file each time the engine starts.'}
      </p>
    </>
  );
}

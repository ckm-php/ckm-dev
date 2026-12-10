import { useEffect, useState } from 'react';
import type {
  Bridge,
  MysqlSettings,
  NginxSettings,
  ServiceSettingsInfo,
  ServiceSettingsName,
} from '../../bridge';
import { ErrorBanner } from '../../components';
import { mapError, type MappedError } from '../../state/errorMap';
import {
  MYSQL_RULES,
  mysqlDraft,
  mysqlProblems,
  mysqlSettings,
  NGINX_RULES,
  nginxDraft,
  nginxProblems,
  nginxSettings,
} from '../../state/settingsForm';
import type { StatusState } from '../../state/useStatus';
import { Loading, NumberField, SettingsForm, useSettingsSave } from './fields';

interface ServiceSettingsTabProps {
  bridge: Bridge;
  name: ServiceSettingsName;
  run: StatusState['run'];
  busy: boolean;
}

/** The Nginx or MySQL basics. */
export function ServiceSettingsTab({ bridge, name, run, busy }: ServiceSettingsTabProps) {
  const [loaded, setLoaded] = useState<{
    info: ServiceSettingsInfo;
    revision: number;
    saved: boolean;
  } | null>(null);
  const [error, setError] = useState<MappedError | null>(null);

  useEffect(() => {
    let live = true;
    bridge.serviceSettings(name).then(
      (info) => live && setLoaded({ info, revision: 0, saved: false }),
      (reason: unknown) => live && setError(mapError(reason)),
    );
    return () => {
      live = false;
    };
  }, [bridge, name]);

  if (error) return <ErrorBanner error={error} />;
  if (!loaded) return <Loading />;

  const onSaved = (info: ServiceSettingsInfo) =>
    setLoaded((current) => ({ info, revision: (current?.revision ?? 0) + 1, saved: true }));
  const { info } = loaded;
  return info.name === 'nginx' ? (
    <NginxForm
      key={loaded.revision}
      bridge={bridge}
      settings={info.settings}
      defaults={info.defaults}
      saved={loaded.saved}
      run={run}
      busy={busy}
      onSaved={onSaved}
    />
  ) : (
    <MysqlForm
      key={loaded.revision}
      bridge={bridge}
      settings={info.settings}
      defaults={info.defaults}
      saved={loaded.saved}
      run={run}
      busy={busy}
      onSaved={onSaved}
    />
  );
}

interface FormProps<S> {
  bridge: Bridge;
  settings: S;
  defaults: S;
  /** The form was read again after a save. */
  saved: boolean;
  run: StatusState['run'];
  busy: boolean;
  onSaved: (info: ServiceSettingsInfo) => void;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

const placeholder = (value: number | undefined) => (value === undefined ? '' : String(value));

const INTRO = 'An empty field keeps its default, shown in grey.';

const NGINX_FIELDS: { key: keyof typeof NGINX_RULES; label: string; note?: string }[] = [
  { key: 'client_max_body_size_mb', label: 'Max request body' },
  { key: 'keepalive_timeout', label: 'Keep-alive timeout', note: '0 turns it off.' },
];

function NginxForm({
  bridge,
  settings,
  defaults,
  saved,
  run,
  busy,
  onSaved,
}: FormProps<NginxSettings>) {
  const [initial] = useState(() => nginxDraft(settings));
  const [draft, setDraft] = useState(initial);
  const { save, saving, error, clearError } = useSettingsSave(run);
  const problems = nginxProblems(draft);
  const empty = nginxDraft({});

  return (
    <SettingsForm
      label="Nginx settings"
      changed={!same(draft, initial)}
      atDefaults={same(draft, empty)}
      valid={Object.keys(problems).length === 0}
      busy={busy}
      saving={saving}
      saved={saved}
      error={error}
      onDismissError={clearError}
      onReset={() => setDraft(empty)}
      onSave={() =>
        save(
          () => bridge.saveServiceSettings({ name: 'nginx', settings: nginxSettings(draft) }),
          onSaved,
        )
      }
    >
      <p className="muted settings-intro">{INTRO}</p>
      <div className="form-grid">
        {NGINX_FIELDS.map(({ key, label, note }) => (
          <NumberField
            key={key}
            label={label}
            value={draft[key]}
            onChange={(value) => setDraft((current) => ({ ...current, [key]: value }))}
            rule={NGINX_RULES[key]}
            placeholder={placeholder(defaults[key])}
            problem={problems[key]}
            note={note}
          />
        ))}
      </div>
    </SettingsForm>
  );
}

const MYSQL_FIELDS: { key: keyof typeof MYSQL_RULES; label: string }[] = [
  { key: 'max_connections', label: 'Max connections' },
  { key: 'innodb_buffer_pool_size_mb', label: 'InnoDB buffer pool' },
  { key: 'max_allowed_packet_mb', label: 'Max allowed packet' },
];

function MysqlForm({
  bridge,
  settings,
  defaults,
  saved,
  run,
  busy,
  onSaved,
}: FormProps<MysqlSettings>) {
  const [initial] = useState(() => mysqlDraft(settings));
  const [draft, setDraft] = useState(initial);
  const { save, saving, error, clearError } = useSettingsSave(run);
  const problems = mysqlProblems(draft);
  const empty = mysqlDraft({});
  const port = useMysqlPort(bridge);

  return (
    <SettingsForm
      label="MySQL settings"
      changed={!same(draft, initial)}
      atDefaults={same(draft, empty)}
      valid={Object.keys(problems).length === 0}
      busy={busy}
      saving={saving}
      saved={saved}
      error={error}
      onDismissError={clearError}
      onReset={() => setDraft(empty)}
      onSave={() =>
        save(
          () => bridge.saveServiceSettings({ name: 'mysql', settings: mysqlSettings(draft) }),
          onSaved,
        )
      }
    >
      <p className="muted settings-intro">
        {INTRO} MySQL listens on 127.0.0.1 only; its address, port and data folder are fixed.
      </p>
      <div className="form-grid">
        {MYSQL_FIELDS.map(({ key, label }) => (
          <NumberField
            key={key}
            label={label}
            value={draft[key]}
            onChange={(value) => setDraft((current) => ({ ...current, [key]: value }))}
            rule={MYSQL_RULES[key]}
            placeholder={placeholder(defaults[key])}
            problem={problems[key]}
          />
        ))}
        <label className="field">
          Port
          <input className="input" value={port ?? '—'} readOnly />
          <span className="field-hint">Fixed.</span>
        </label>
      </div>
    </SettingsForm>
  );
}

/** MySQL's fixed port, from the port check (it answers whether or not the engine runs). */
function useMysqlPort(bridge: Bridge): number | null {
  const [port, setPort] = useState<number | null>(null);
  useEffect(() => {
    let live = true;
    bridge.checkPorts().then(
      (ports) => live && setPort(ports.find((item) => item.label === 'MySQL')?.port ?? null),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [bridge]);
  return port;
}

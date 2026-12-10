import { useEffect, useState } from 'react';
import type {
  Bridge,
  FpmMode,
  PhpErrorReporting,
  PhpExtensionInfo,
  PhpSettingsInfo,
} from '../../bridge';
import { ErrorBanner, Switch } from '../../components';
import { mapError, type MappedError } from '../../state/errorMap';
import {
  extensionsDraft,
  FPM_RULES,
  fpmDraft,
  fpmProblems,
  MAX_DIRECTIVES_BYTES,
  PHP_INI_RULES,
  phpIniDraft,
  phpIniProblems,
  withExtensions,
  withFpm,
  withPhpIni,
  type FpmDraft,
  type PhpIniDraft,
  type PhpIniNumber,
} from '../../state/settingsForm';
import type { StatusState } from '../../state/useStatus';
import {
  ChoiceField,
  Loading,
  NumberField,
  SettingsForm,
  SettingSwitch,
  useSettingsSave,
} from './fields';

type PhpTab = 'settings' | 'fpm' | 'extensions';

interface PhpSettingsTabProps {
  bridge: Bridge;
  /** `8.5`. */
  line: string;
  tab: PhpTab;
  run: StatusState['run'];
  busy: boolean;
}

/**
 * One PHP line's Settings, FPM or Extensions tab. Each reads the line's settings when it opens
 * and saves them whole with only its own part changed, so a save never drops another tab's part.
 */
export function PhpSettingsTab({ bridge, line, tab, run, busy }: PhpSettingsTabProps) {
  // `revision` remounts the form on each new read, so its draft starts from what is stored.
  const [loaded, setLoaded] = useState<{
    info: PhpSettingsInfo;
    revision: number;
    saved: boolean;
  } | null>(null);
  const [error, setError] = useState<MappedError | null>(null);

  useEffect(() => {
    let live = true;
    bridge.phpSettings(line).then(
      (info) => live && setLoaded({ info, revision: 0, saved: false }),
      (reason: unknown) => live && setError(mapError(reason)),
    );
    return () => {
      live = false;
    };
  }, [bridge, line]);

  if (error) return <ErrorBanner error={error} />;
  if (!loaded) return <Loading />;

  const props: PhpFormProps = {
    bridge,
    info: loaded.info,
    saved: loaded.saved,
    run,
    busy,
    onSaved: (info) =>
      setLoaded((current) => ({ info, revision: (current?.revision ?? 0) + 1, saved: true })),
  };
  const key = loaded.revision;
  if (tab === 'settings') return <PhpIniForm key={key} {...props} />;
  if (tab === 'fpm') return <FpmForm key={key} {...props} />;
  return <ExtensionsForm key={key} {...props} />;
}

interface PhpFormProps {
  bridge: Bridge;
  info: PhpSettingsInfo;
  /** The form was read again after a save. */
  saved: boolean;
  run: StatusState['run'];
  busy: boolean;
  onSaved: (info: PhpSettingsInfo) => void;
}

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

const ERROR_REPORTING: readonly { value: PhpErrorReporting; label: string }[] = [
  { value: 'all', label: 'E_ALL' },
  { value: 'no_deprecated', label: 'E_ALL & ~E_DEPRECATED' },
  { value: 'errors_only', label: 'Errors only' },
];

const INI_LABELS: Record<PhpIniNumber, string> = {
  memory_limit_mb: 'Memory limit',
  upload_max_filesize_mb: 'Max upload size',
  post_max_size_mb: 'Max POST size',
  max_execution_time: 'Max execution time',
  max_input_time: 'Max input time',
  max_input_vars: 'Max input vars',
};

const INI_NOTES: Partial<Record<PhpIniNumber, string>> = {
  max_execution_time: '0: no limit.',
  max_input_time: '0: no limit.',
};

/** The php.ini form and the Additional directives. */
function PhpIniForm({ bridge, info, saved, run, busy, onSaved }: PhpFormProps) {
  const [initial] = useState(() => phpIniDraft(info.settings));
  const [draft, setDraft] = useState(initial);
  const { save, saving, error, clearError } = useSettingsSave(run);
  const defaults = info.defaults.ini;
  const problems = phpIniProblems(draft, defaults);
  const set = <K extends keyof PhpIniDraft>(key: K, value: PhpIniDraft[K]) =>
    setDraft((current) => ({ ...current, [key]: value }));
  const empty = phpIniDraft({});
  const bytes = new TextEncoder().encode(draft.directives).length;

  return (
    <SettingsForm
      label={`PHP ${info.line} settings`}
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
        save(() => bridge.savePhpSettings(info.line, withPhpIni(info.settings, draft)), onSaved)
      }
    >
      <p className="muted settings-intro">
        An empty field keeps its default, shown in grey. Sizes are in MB and times in seconds.
      </p>
      <div className="form-grid">
        {(Object.keys(PHP_INI_RULES) as PhpIniNumber[]).map((key) => (
          <NumberField
            key={key}
            label={INI_LABELS[key]}
            value={draft[key]}
            onChange={(value) => set(key, value)}
            rule={PHP_INI_RULES[key]}
            // max_input_time has no default of its own: PHP follows the execution time.
            placeholder={defaults[key] !== undefined ? String(defaults[key]) : 'As execution time'}
            problem={problems[key]}
            note={INI_NOTES[key]}
          />
        ))}
        <label className="field">
          Timezone
          <input
            className="input"
            value={draft.date_timezone}
            placeholder={defaults.date_timezone}
            onChange={(event) => set('date_timezone', event.target.value)}
            aria-invalid={problems.date_timezone !== undefined}
            autoComplete="off"
            spellCheck={false}
          />
          <span className={problems.date_timezone ? 'field-hint field-error' : 'field-hint'}>
            {problems.date_timezone ?? 'A name such as Asia/Yangon.'}
          </span>
        </label>
        <ChoiceField
          label="Error reporting"
          value={draft.error_reporting}
          fallback={defaults.error_reporting}
          choices={ERROR_REPORTING}
          onChange={(value) => set('error_reporting', value)}
          hint="Which errors PHP reports."
        />
      </div>
      <div className="runtime-switches">
        <SettingSwitch
          label="Display errors"
          value={draft.display_errors}
          fallback={defaults.display_errors}
          onChange={(value) => set('display_errors', value)}
        />
        <SettingSwitch
          label="Short open tag"
          value={draft.short_open_tag}
          fallback={defaults.short_open_tag}
          onChange={(value) => set('short_open_tag', value)}
        />
        <SettingSwitch
          label="OPcache"
          value={draft.opcache_enable}
          fallback={defaults.opcache_enable}
          onChange={(value) => set('opcache_enable', value)}
        />
      </div>
      <label className="field">
        Additional directives
        <textarea
          className="input settings-directives"
          value={draft.directives}
          rows={5}
          placeholder="opcache.jit = tracing"
          onChange={(event) => set('directives', event.target.value)}
          aria-invalid={problems.directives !== undefined}
          spellCheck={false}
        />
        <span className={problems.directives ? 'field-hint field-error' : 'field-hint'}>
          {problems.directives ??
            `One key = value per line. Sections, comments and extension lines are refused, and CK Dev’s own paths always win. ${bytes} of ${MAX_DIRECTIVES_BYTES} bytes.`}
        </span>
      </label>
    </SettingsForm>
  );
}

const PM_MODES: readonly { value: FpmMode; label: string }[] = [
  { value: 'static', label: 'Static' },
  { value: 'dynamic', label: 'Dynamic' },
  { value: 'ondemand', label: 'On demand' },
];

const PM_HINTS: Record<FpmMode, string> = {
  static: 'Always runs max children workers.',
  dynamic: 'Keeps between the spare counts idle.',
  ondemand: 'Starts workers only when requests come.',
};

const FPM_LABELS: Record<keyof typeof FPM_RULES, string> = {
  max_children: 'Max children',
  start_servers: 'Start servers',
  min_spare_servers: 'Min spare servers',
  max_spare_servers: 'Max spare servers',
  request_terminate_timeout: 'Request timeout',
};

const SPARE_FIELDS: readonly (keyof FpmDraft)[] = [
  'start_servers',
  'min_spare_servers',
  'max_spare_servers',
];

/** How PHP-FPM runs its workers. */
function FpmForm({ bridge, info, saved, run, busy, onSaved }: PhpFormProps) {
  const [initial] = useState(() => fpmDraft(info.settings));
  const [draft, setDraft] = useState(initial);
  const { save, saving, error, clearError } = useSettingsSave(run);
  const defaults = info.defaults.fpm;
  const problems = fpmProblems(draft, defaults);
  const empty = fpmDraft({});
  const mode = draft.pm ?? defaults.pm ?? 'dynamic';

  return (
    <SettingsForm
      label={`PHP ${info.line} FPM`}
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
        save(() => bridge.savePhpSettings(info.line, withFpm(info.settings, draft)), onSaved)
      }
    >
      <p className="muted settings-intro">
        An empty field keeps its default, shown in grey. Under Dynamic, min spare ≤ start ≤ max
        spare ≤ max children.
      </p>
      <div className="form-grid">
        <ChoiceField
          label="Process manager"
          value={draft.pm}
          fallback={defaults.pm}
          choices={PM_MODES}
          onChange={(value) => setDraft((current) => ({ ...current, pm: value }))}
          hint={PM_HINTS[mode]}
        />
        {(Object.keys(FPM_RULES) as (keyof typeof FPM_RULES)[]).map((key) => (
          <NumberField
            key={key}
            label={FPM_LABELS[key]}
            value={draft[key]}
            onChange={(value) => setDraft((current) => ({ ...current, [key]: value }))}
            rule={FPM_RULES[key]}
            placeholder={defaults[key] !== undefined ? String(defaults[key]) : ''}
            problem={problems[key]}
            note={
              key === 'request_terminate_timeout'
                ? '0: no limit.'
                : SPARE_FIELDS.includes(key) && mode !== 'dynamic'
                  ? 'Used by Dynamic only.'
                  : undefined
            }
          />
        ))}
      </div>
    </SettingsForm>
  );
}

const CLASS_TEXT: Record<PhpExtensionInfo['class'], string> = {
  builtin: 'Always on.',
  default: 'On by default.',
  optional: 'Off by default.',
};

/** Each extension's switch; the built-in ones are always on. */
function ExtensionsForm({ bridge, info, saved, run, busy, onSaved }: PhpFormProps) {
  const [initial] = useState(() => extensionsDraft(info.extensions));
  const [draft, setDraft] = useState(initial);
  const { save, saving, error, clearError } = useSettingsSave(run);
  const defaults = Object.fromEntries(
    info.extensions.map((ext) => [ext.name, ext.class !== 'optional']),
  );
  const choosable = info.extensions.filter((ext) => ext.class !== 'builtin');
  const builtin = info.extensions.filter((ext) => ext.class === 'builtin');

  return (
    <SettingsForm
      label={`PHP ${info.line} extensions`}
      changed={!same(draft, initial)}
      atDefaults={same(draft, defaults)}
      valid
      busy={busy}
      saving={saving}
      saved={saved}
      error={error}
      onDismissError={clearError}
      onReset={() => setDraft(defaults)}
      onSave={() =>
        save(
          () =>
            bridge.savePhpSettings(
              info.line,
              withExtensions(info.settings, info.extensions, draft),
            ),
          onSaved,
        )
      }
    >
      <section aria-label="Bundled extensions">
        <h3 className="runtime-section-title">Bundled extensions</h3>
        <div className="extension-grid">
          {choosable.map((ext) => (
            <Switch
              key={ext.name}
              label={ext.name}
              description={CLASS_TEXT[ext.class]}
              checked={draft[ext.name] ?? false}
              onChange={(on) => setDraft((current) => ({ ...current, [ext.name]: on }))}
            />
          ))}
        </div>
      </section>
      {builtin.length > 0 && (
        <section aria-label="Built in">
          <h3 className="runtime-section-title">Built in</h3>
          <div className="extension-grid">
            {builtin.map((ext) => (
              <Switch
                key={ext.name}
                label={ext.name}
                description={CLASS_TEXT.builtin}
                checked
                disabled
                onChange={() => undefined}
              />
            ))}
          </div>
        </section>
      )}
    </SettingsForm>
  );
}

import { useId, useState, type FormEvent, type ReactNode } from 'react';
import { Banner, Button, ErrorBanner, Switch } from '../../components';
import { mapError, type MappedError } from '../../state/errorMap';
import { rangeText, type NumberRule } from '../../state/settingsForm';
import type { StatusState } from '../../state/useStatus';

interface NumberFieldProps {
  label: string;
  value: string;
  onChange: (value: string) => void;
  rule: NumberRule;
  /** What an empty field means, shown greyed in it. */
  placeholder: string;
  problem?: string;
  /** Shown after the range while there is no problem. */
  note?: string;
}

/** A whole-number field: text, so a typo is refused rather than read as "not set". */
export function NumberField({
  label,
  value,
  onChange,
  rule,
  placeholder,
  problem,
  note,
}: NumberFieldProps) {
  const hintId = useId();
  const input = (
    <input
      className="input"
      inputMode="numeric"
      value={value}
      placeholder={placeholder}
      onChange={(event) => onChange(event.target.value)}
      aria-invalid={problem !== undefined}
      aria-describedby={hintId}
      autoComplete="off"
      spellCheck={false}
    />
  );
  return (
    <label className="field">
      {label}
      {rule.unit ? (
        <span className="input-with-suffix">
          {input}
          <span className="input-suffix" aria-hidden="true">
            {rule.unit}
          </span>
        </span>
      ) : (
        input
      )}
      <span id={hintId} className={problem ? 'field-hint field-error' : 'field-hint'}>
        {problem ?? (note ? `${rangeText(rule)}. ${note}` : `${rangeText(rule)}.`)}
      </span>
    </label>
  );
}

interface ChoiceFieldProps<T extends string> {
  label: string;
  /** Undefined: not set, so the default shows. */
  value: T | undefined;
  fallback: T | undefined;
  choices: readonly { value: T; label: string }[];
  /** Picking the default unsets the field. */
  onChange: (value: T | undefined) => void;
  hint?: string;
}

/** A fixed choice; the default is marked, and choosing it stores nothing. */
export function ChoiceField<T extends string>({
  label,
  value,
  fallback,
  choices,
  onChange,
  hint,
}: ChoiceFieldProps<T>) {
  return (
    <label className="field">
      {label}
      <select
        className="input"
        value={value ?? fallback ?? ''}
        onChange={(event) => {
          const next = event.target.value as T;
          onChange(next === fallback ? undefined : next);
        }}
      >
        {choices.map((choice) => (
          <option key={choice.value} value={choice.value}>
            {choice.value === fallback ? `${choice.label} (default)` : choice.label}
          </option>
        ))}
      </select>
      {hint && <span className="field-hint">{hint}</span>}
    </label>
  );
}

interface SettingSwitchProps {
  label: string;
  value: boolean | undefined;
  fallback: boolean | undefined;
  /** Switching to the default unsets the field. */
  onChange: (value: boolean | undefined) => void;
}

/** An on/off setting; its description names the default. */
export function SettingSwitch({ label, value, fallback, onChange }: SettingSwitchProps) {
  const defaultText = fallback === undefined ? null : fallback ? 'on' : 'off';
  return (
    <Switch
      label={label}
      description={defaultText ? `Default: ${defaultText}.` : undefined}
      checked={value ?? fallback ?? false}
      onChange={(next) => onChange(next === fallback ? undefined : next)}
    />
  );
}

/**
 * A settings save through the status poller's `run`, since applying restarts the engine. `run`
 * skips the action while another one runs, so only a reply that arrived counts as saved.
 */
export function useSettingsSave(run: StatusState['run']) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<MappedError | null>(null);

  const save = <T,>(action: () => Promise<T>, onSaved: (result: T) => void) => {
    setError(null);
    setSaving(true);
    const reply: { value?: T; arrived: boolean } = { arrived: false };
    run(async () => {
      reply.value = await action();
      reply.arrived = true;
    })
      .then(
        () => {
          if (reply.arrived) onSaved(reply.value as T);
        },
        (reason: unknown) => setError(mapError(reason)),
      )
      .finally(() => setSaving(false));
  };

  return { save, saving, error, clearError: () => setError(null) };
}

interface SettingsFormProps {
  label: string;
  children: ReactNode;
  /** The draft differs from what is stored. */
  changed: boolean;
  /** Every field is already empty (all defaults), so Reset has nothing to do. */
  atDefaults: boolean;
  valid: boolean;
  /** A save or another runtime action is running. */
  busy: boolean;
  saving: boolean;
  /** The last save went through; shown until the next edit. */
  saved: boolean;
  error: MappedError | null;
  onDismissError: () => void;
  onSave: () => void;
  onReset: () => void;
}

/** A settings tab's form: its fields, then Save and Reset to defaults, and what Save does. */
export function SettingsForm({
  label,
  children,
  changed,
  atDefaults,
  valid,
  busy,
  saving,
  saved,
  error,
  onDismissError,
  onSave,
  onReset,
}: SettingsFormProps) {
  const canSave = changed && valid && !busy && !saving;
  return (
    <form
      className="settings-form"
      aria-label={label}
      onSubmit={(event: FormEvent) => {
        event.preventDefault();
        if (canSave) onSave();
      }}
    >
      {children}
      {/* Next to Save, where the eye is after pressing it. */}
      {error && <ErrorBanner error={error} onDismiss={onDismissError} />}
      {saved && !changed && !error && <Banner title="Saved." />}
      <div className="form-actions">
        <Button type="submit" variant="primary" loading={saving} disabled={!canSave}>
          Save
        </Button>
        <Button disabled={atDefaults || busy || saving} onClick={onReset}>
          Reset to defaults
        </Button>
      </div>
      <p className="form-note">
        Save restarts the engine for a few seconds: every service stops and starts again, MySQL
        included. Reset to defaults puts every field back to its default; Save then applies it.
      </p>
    </form>
  );
}

/** A tab's data is loading. */
export function Loading() {
  return <p className="muted">Loading…</p>;
}

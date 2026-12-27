import { useEffect, useId, useRef, useState } from 'react';
import { runningDirChoices, toWebDir, webDirProblem } from '../state/siteForm';

/** The select's value for Custom path; a backslash, which no running directory may hold. */
const CUSTOM = '\\custom';

interface RunningDirFieldProps {
  /** The running directory as stored. */
  value: string;
  /** The folder's subfolders; null until a detect answers. */
  subfolders: readonly string[] | null;
  hint: string;
  onChange: (value: string) => void;
}

/** The running-directory select, with a text field for a path it does not list. */
export function RunningDirField({ value, subfolders, hint, onChange }: RunningDirFieldProps) {
  const selectHintId = useId();
  const hintId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const focusInput = useRef(false);
  // The last detect's subfolders, so typing a new folder does not hide a custom path.
  const [known, setKnown] = useState(subfolders);
  if (subfolders !== null && subfolders !== known) setKnown(subfolders);
  const [typed, setTyped] = useState<string | null>(null);
  // Text left from before the value was changed from outside (a new folder) no longer counts.
  const text = typed !== null && toWebDir(typed) === value ? typed : null;
  const custom = text !== null || (known !== null && value !== '' && !known.includes(value));
  const shown = text ?? (value === '' ? '' : `/${value}`);
  const problem = webDirProblem(value);

  useEffect(() => {
    if (!custom || !focusInput.current) return;
    focusInput.current = false;
    inputRef.current?.focus();
  }, [custom]);

  return (
    <>
      <div className="field">
        <label className="field">
          Running directory
          <select
            className="input"
            value={custom ? CUSTOM : value}
            aria-describedby={selectHintId}
            onChange={(event) => {
              const next = event.target.value;
              if (next === CUSTOM) {
                focusInput.current = true;
                setTyped(shown);
                return;
              }
              setTyped(null);
              onChange(next);
            }}
          >
            {runningDirChoices(known ?? [], custom ? '' : value).map((choice) => (
              <option key={choice.value} value={choice.value}>
                {choice.label}
              </option>
            ))}
            <option value={CUSTOM}>Custom path…</option>
          </select>
        </label>
        <span id={selectHintId} className="field-hint">
          {hint}
        </span>
      </div>
      {custom && (
        <div className="field">
          <label className="field">
            Custom running directory
            <input
              ref={inputRef}
              className="input"
              value={shown}
              onChange={(event) => {
                setTyped(event.target.value);
                onChange(toWebDir(event.target.value));
              }}
              aria-invalid={problem !== null}
              aria-describedby={hintId}
              placeholder="/public/app"
              autoComplete="off"
              spellCheck={false}
            />
          </label>
          <span id={hintId} className={problem ? 'field-hint field-error' : 'field-hint'}>
            {problem ?? 'A folder inside the site directory.'}
          </span>
        </div>
      )}
    </>
  );
}

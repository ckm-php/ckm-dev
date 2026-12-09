import { cx } from './cx';
import { Circle, CircleCheck, CircleExclamationPoint, LoaderCircle } from './icons';

export type StepListStatus = 'pending' | 'running' | 'done' | 'failed';

export interface StepListItem {
  id: string;
  label: string;
  status: StepListStatus;
  /** The line under the label: a hint before the step, what it did after. */
  note?: string | null;
  /** A softer problem shown in the warning colour; the step still counts as done. */
  warning?: string | null;
  /** Shown in place of the note when the step failed. */
  error?: string | null;
}

const STATUS_WORD: Record<StepListStatus, string> = {
  pending: 'Waiting',
  running: 'In progress',
  done: 'Done',
  failed: 'Failed',
};

/** A vertical list of steps, each with an icon for its state and a word for screen readers. */
export function StepList({ steps, label }: { steps: StepListItem[]; label: string }) {
  return (
    <ol className="step-list" aria-label={label}>
      {steps.map((step) => (
        <li key={step.id} className={cx('step', `step-${step.status}`)}>
          <span className="step-icon" aria-hidden="true">
            {step.status === 'done' && <CircleCheck size={18} />}
            {step.status === 'failed' && <CircleExclamationPoint size={18} />}
            {step.status === 'running' && <LoaderCircle size={18} className="step-spin" />}
            {step.status === 'pending' && <Circle size={18} />}
          </span>
          <div className="step-text">
            <p className="step-label">
              {step.label}
              <span className="visually-hidden">: {STATUS_WORD[step.status]}</span>
            </p>
            {step.status === 'failed' && step.error ? (
              <p className="step-error">{step.error}</p>
            ) : (
              step.note && <p className="step-note">{step.note}</p>
            )}
            {step.warning && <p className="step-warning">{step.warning}</p>}
          </div>
        </li>
      ))}
    </ol>
  );
}

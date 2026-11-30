/** The wording of the active-operation line, so tests can pin it. */

export type OperationVerb = 'Installing' | 'Updating' | 'Selecting' | 'Removing';

/** `Installing php 8.5.13-ck1…` — one shape for every lifecycle action. */
export function operationLabel(verb: OperationVerb, name: string, version: string): string {
  return `${verb} ${name} ${version}…`;
}

/** `34 s`, then `1 m 05 s` from the first minute on. */
export function formatElapsed(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds));
  if (whole < 60) {
    return `${whole} s`;
  }
  const minutes = Math.floor(whole / 60);
  const rest = whole % 60;
  return `${minutes} m ${String(rest).padStart(2, '0')} s`;
}

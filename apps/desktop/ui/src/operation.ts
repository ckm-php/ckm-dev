/** The verbs of the active-operation line. */
export type OperationVerb = 'Installing' | 'Updating' | 'Removing';

/** `Installing PHP 8.5.13…` — one shape for every lifecycle action. */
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

/** `under a minute old`, `3 minutes old`, `2 hours old`; the panel's age line. */
export function catalogAgeText(seconds: number | null): string {
  if (seconds === null) {
    return 'not fetched yet';
  }
  if (seconds < 60) {
    return 'under a minute old';
  }
  if (seconds < 3600) {
    const minutes = Math.floor(seconds / 60);
    return `${minutes} minute${minutes === 1 ? '' : 's'} old`;
  }
  const hours = Math.floor(seconds / 3600);
  return `${hours} hour${hours === 1 ? '' : 's'} old`;
}

/** Dotted numbers first, then the `-ck<N>` revision, as the core orders versions. */
export function compareVersions(a: string, b: string): number {
  const [coreA, revisionA = '0'] = a.split('-ck');
  const [coreB, revisionB = '0'] = b.split('-ck');
  const numbersA = coreA.split('.').map(Number);
  const numbersB = coreB.split('.').map(Number);
  for (let index = 0; index < Math.max(numbersA.length, numbersB.length); index += 1) {
    const difference = (numbersA[index] ?? 0) - (numbersB[index] ?? 0);
    if (difference !== 0) {
      return difference;
    }
  }
  return Number(revisionA) - Number(revisionB);
}

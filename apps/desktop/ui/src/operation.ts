/** The verbs of the active-operation line. */
export type OperationVerb = 'Installing' | 'Updating' | 'Removing';

/** `Installing PHP 8.5.13…` — one shape for every lifecycle action. */
export function operationLabel(verb: OperationVerb, name: string, version: string): string {
  return `${verb} ${name} ${version}…`;
}

/** `run` answers `false` while another runs, so the caller must not report it done. */
export function singleRunner() {
  let running = false;
  return {
    busy: () => running,
    run: async (action: () => Promise<void>): Promise<boolean> => {
      if (running) return false;
      running = true;
      try {
        await action();
        return true;
      } finally {
        running = false;
      }
    },
  };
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

type VersionBuild =
  { kind: 'ck'; number: number } | { kind: 'dated'; date: string; number: number };

// As `ck_core::version`: the build starts at the first `-`; `ck` from 1, no leading zero.
const CK_BUILD = /^([^-]*)-ck([1-9]\d*)$/;
const DATED_BUILD = /^([^-]*)-(\d{4}(?:0[1-9]|1[0-2])(?:0[1-9]|[12]\d|3[01]))-(0[1-9]|[1-9]\d)$/;

/** Other text stays in `upstream`. */
export function parseVersion(version: string): { upstream: string; build: VersionBuild | null } {
  const ck = CK_BUILD.exec(version);
  if (ck) {
    return { upstream: ck[1], build: { kind: 'ck', number: Number(ck[2]) } };
  }
  const dated = DATED_BUILD.exec(version);
  if (dated) {
    const [, upstream, date, number] = dated;
    return { upstream, build: { kind: 'dated', date, number: Number(number) } };
  }
  return { upstream: version, build: null };
}

function buildRank(build: VersionBuild | null): [number, number, number] {
  if (build === null) {
    return [0, 0, 0];
  }
  return build.kind === 'ck' ? [1, 0, build.number] : [2, Number(build.date), build.number];
}

/** Dotted numbers, then the build tag, as the core does. */
export function compareVersions(a: string, b: string): number {
  const parsedA = parseVersion(a);
  const parsedB = parseVersion(b);
  const numbersA = parsedA.upstream.split('.').map(Number);
  const numbersB = parsedB.upstream.split('.').map(Number);
  for (let index = 0; index < Math.max(numbersA.length, numbersB.length); index += 1) {
    const difference = (numbersA[index] || 0) - (numbersB[index] || 0);
    if (difference !== 0) {
      return difference;
    }
  }
  const rankA = buildRank(parsedA.build);
  const rankB = buildRank(parsedB.build);
  return rankA[0] - rankB[0] || rankA[1] - rankB[1] || rankA[2] - rankB[2];
}

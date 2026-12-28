import type { ShimsStatus } from '../bridge';

export interface ShimsView {
  /** At least one of the commands is CK Dev's. */
  on: boolean;
  notes: string[];
}

/** The switch's state and the lines under it. */
export function shimsView(status: ShimsStatus): ShimsView {
  const notes = status.tools
    .filter(({ state }) => state === 'foreign')
    .map(({ tool }) => `${tool}: your own file is there, left alone`);
  if (!status.dir_on_path) {
    notes.push('~/.local/bin is not on your PATH yet. Log out and back in, or add it yourself.');
  }
  // Another php only matters while ours is in place.
  const php = status.tools.find(({ tool }) => tool === 'php');
  if (
    php?.state === 'ours' &&
    status.first_php !== null &&
    status.first_php !== `${status.dir}/php`
  ) {
    notes.push(`php runs ${status.first_php} first`);
  }
  return { on: status.tools.some(({ state }) => state === 'ours'), notes };
}

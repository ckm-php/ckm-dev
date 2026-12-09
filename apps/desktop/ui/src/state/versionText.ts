import type { CatalogChange, CatalogUpdate } from '../bridge';

/**
 * The version the window shows: the upstream one, without our `-ck<N>` build tag
 * (`8.5.13-ck2` reads `8.5.13`). The bridge's runtime actions still take the full version.
 */
export function versionText(version: string): string {
  return /^(.*)-ck\d+$/.exec(version)?.[1] ?? version;
}

/** The build number of `-ck<N>`; null without one. */
function buildOf(version: string): number | null {
  const match = /-ck(\d+)$/.exec(version);
  return match ? Number(match[1]) : null;
}

/** The Update button: `Update to 8.5.14`, or `Update (rebuild 2)` when only our build changed. */
export function updateLabel(update: Pick<CatalogUpdate, 'kind' | 'newest'>): string {
  if (update.kind === 'rebuild') {
    const build = buildOf(update.newest);
    return build === null ? 'Update (rebuild)' : `Update (rebuild ${build})`;
  }
  return `Update to ${versionText(update.newest)}`;
}

/** One change's heading in the notes: `8.5.14`, or `8.5.13 (rebuild 2)` for a later build. */
export function changeHeading(change: Pick<CatalogChange, 'upstream' | 'build'>): string {
  return change.build !== null && change.build > 1
    ? `${change.upstream} (rebuild ${change.build})`
    : change.upstream;
}

export const NO_CHANGE_NOTES = 'No change notes for this update.';

/** The changes that carry notes, newest first; empty means the dialog shows NO_CHANGE_NOTES. */
export function changesWithNotes(changes: readonly CatalogChange[]): CatalogChange[] {
  return changes.filter((change) => change.notes !== null && change.notes.trim() !== '');
}

/** A version with its build always named (`8.5.13 (build 1)`), where two builds can sit side by side. */
export function buildText(row: { upstream: string; build: number | null }): string {
  return row.build === null ? row.upstream : `${row.upstream} (build ${row.build})`;
}

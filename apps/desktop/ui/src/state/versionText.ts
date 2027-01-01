import type { CatalogChange, CatalogUpdate } from '../bridge';
import { parseVersion } from '../operation';

/** The upstream version, without our build tag. */
export function versionText(version: string): string {
  return parseVersion(version).upstream;
}

/** The Update button: `Update to 8.5.14`, or `Update` when only our build changed. */
export function updateLabel(update: Pick<CatalogUpdate, 'kind' | 'newest'>): string {
  return update.kind === 'rebuild' ? 'Update' : `Update to ${versionText(update.newest)}`;
}

/** One change's heading in the notes: `8.5.14`, or `8.5.13 (build 2)` for a rebuild. */
export function changeHeading(
  change: Pick<CatalogChange, 'upstream' | 'build' | 'rebuild'>,
): string {
  return change.rebuild && change.build !== null
    ? `${change.upstream} (build ${change.build})`
    : change.upstream;
}

export const NO_CHANGE_NOTES = 'No change notes for this update.';

/** Empty means NO_CHANGE_NOTES. */
export function changesWithNotes(changes: readonly CatalogChange[]): CatalogChange[] {
  return changes.filter((change) => change.notes !== null && change.notes.trim() !== '');
}

/** Where two builds can sit side by side. */
export function buildText(row: { upstream: string; build: string | null }): string {
  return row.build === null ? row.upstream : `${row.upstream} (build ${row.build})`;
}

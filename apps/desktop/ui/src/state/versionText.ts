import type { CatalogChange, CatalogUpdate } from '../bridge';
import { parseVersion } from '../operation';

/**
 * The version the window shows: the upstream one, without our build tag
 * (`8.5.13-ck2` and `8.5.13-20261227-01` read `8.5.13`). The bridge's runtime actions still take
 * the full version.
 */
export function versionText(version: string): string {
  return parseVersion(version).upstream;
}

/** The Update button: `Update to 8.5.14`, or `Update (build 2026-12-27)` when only our build changed. */
export function updateLabel(update: Pick<CatalogUpdate, 'kind' | 'newest' | 'changes'>): string {
  if (update.kind === 'rebuild') {
    // The changes are newest first, so the first one is `newest`. The core always
    // sends it with a label; the plain text only guards a malformed reply.
    const label = update.changes[0]?.build ?? null;
    return label === null ? 'Update (new build)' : `Update (build ${label})`;
  }
  return `Update to ${versionText(update.newest)}`;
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

/** The changes that carry notes, newest first; empty means the dialog shows NO_CHANGE_NOTES. */
export function changesWithNotes(changes: readonly CatalogChange[]): CatalogChange[] {
  return changes.filter((change) => change.notes !== null && change.notes.trim() !== '');
}

/** A version with its build always named (`8.5.13 (build 1)`), where two builds can sit side by side. */
export function buildText(row: { upstream: string; build: string | null }): string {
  return row.build === null ? row.upstream : `${row.upstream} (build ${row.build})`;
}

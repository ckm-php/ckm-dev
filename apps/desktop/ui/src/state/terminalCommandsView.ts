import type { TerminalCommandsStatus } from '../bridge';

export interface TerminalCommandsView {
  on: boolean;
  notes: string[];
}

const NOT_ON_PATH =
  "Not found in a terminal yet? Log out and back in once. If it is still not found, add ~/.local/bin to your shell's PATH.";

const LINKED =
  '~/.local or ~/.local/bin is a link, so the terminal commands are not written there.';

/** The switch's state and the lines under it; nothing needs attention while it is off. */
export function terminalCommandsView(status: TerminalCommandsStatus): TerminalCommandsView {
  if (!status.enabled) return { on: false, notes: [] };
  if (status.problem === 'bin_dir_linked') return { on: true, notes: [LINKED] };
  const notes = status.tools
    .filter(({ state }) => state === 'foreign')
    .map(({ tool }) => `${tool}: your own file is there, left alone`);
  if (!status.dir_on_path) notes.push(NOT_ON_PATH);
  for (const { tool, path } of status.first_on_path) {
    notes.push(`Another ${tool} comes first in your terminal: ${path}`);
  }
  return { on: true, notes };
}

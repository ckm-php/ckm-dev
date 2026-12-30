import type { NodeManager, TerminalCommandsStatus } from '../bridge';

export interface TerminalCommandsView {
  on: boolean;
  notes: string[];
}

const NOT_ON_PATH =
  "Not found in a terminal yet? Log out and back in once. If it is still not found, add ~/.local/bin to your shell's PATH.";

const LINKED =
  '~/.local or ~/.local/bin is a link, so the terminal commands are not written there.';

const MANAGER_NAMES: Record<NodeManager, string> = {
  nvm: 'nvm',
  fnm: 'fnm',
  volta: 'Volta',
  asdf: 'asdf',
};

/** What another Node version manager on this computer means; null when there is none. */
export function nodeManagerNote(managers: readonly NodeManager[]): string | null {
  const names = managers.map((manager) => MANAGER_NAMES[manager]);
  if (names.length === 0) return null;
  const last = names[names.length - 1];
  const [listed, verb, one] =
    names.length === 1
      ? [last, 'is', 'it']
      : [`${names.slice(0, -1).join(', ')} and ${last}`, 'are', 'one'];
  return `${listed} ${verb} on this computer: in a terminal where ${one} is loaded, its node comes first. CK Dev changes nothing.`;
}

/** The switch's state and the lines under it; nothing needs attention while it is off. */
export function terminalCommandsView(
  status: TerminalCommandsStatus,
  managers: readonly NodeManager[] = [],
): TerminalCommandsView {
  if (!status.enabled) return { on: false, notes: [] };
  if (status.problem === 'bin_dir_linked') return { on: true, notes: [LINKED] };
  const notes = status.tools
    .filter(({ state }) => state === 'foreign')
    .map(({ tool }) => `${tool}: your own file is there, left alone`);
  if (!status.dir_on_path) notes.push(NOT_ON_PATH);
  for (const { tool, path } of status.first_on_path) {
    notes.push(`Another ${tool} comes first in your terminal: ${path}`);
  }
  const manager = nodeManagerNote(managers);
  if (manager && status.tools.some(({ tool, state }) => tool === 'node' && state === 'ours')) {
    notes.push(manager);
  }
  return { on: true, notes };
}

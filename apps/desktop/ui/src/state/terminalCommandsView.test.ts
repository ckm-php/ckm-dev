import { describe, expect, it } from 'vitest';
import type { TerminalCommandsStatus, TerminalToolState } from '../bridge';
import { nodeManagerNote, terminalCommandsView } from './terminalCommandsView';

function status(
  php: TerminalToolState,
  composer: TerminalToolState,
  over: Partial<TerminalCommandsStatus> = {},
): TerminalCommandsStatus {
  return {
    enabled: true,
    dir_on_path: true,
    first_on_path: [],
    tools: [
      { tool: 'php', state: php },
      { tool: 'composer', state: composer },
    ],
    problem: null,
    ...over,
  };
}

const OFF_PATH =
  "Not found in a terminal yet? Log out and back in once. If it is still not found, add ~/.local/bin to your shell's PATH.";

describe('terminalCommandsView', () => {
  it('follows the stored switch and names only a file that is not ours', () => {
    expect(terminalCommandsView(status('not_installed', 'not_installed'))).toEqual({
      on: true,
      notes: [],
    });
    expect(terminalCommandsView(status('ours', 'missing')).notes).toEqual([]);
    expect(terminalCommandsView(status('ours', 'foreign')).notes).toEqual([
      'composer: your own file is there, left alone',
    ]);
  });

  it('names a missing PATH entry and each program that comes before ours', () => {
    const offPath = status('ours', 'ours', { dir_on_path: false });
    expect(terminalCommandsView(offPath).notes).toEqual([OFF_PATH]);
    const shadowed = status('ours', 'ours', {
      first_on_path: [
        { tool: 'php', path: '/usr/bin/php' },
        { tool: 'composer', path: '/usr/local/bin/composer' },
      ],
    });
    expect(terminalCommandsView(shadowed).notes).toEqual([
      'Another php comes first in your terminal: /usr/bin/php',
      'Another composer comes first in your terminal: /usr/local/bin/composer',
    ]);
  });

  it('names a linked folder instead of the per-tool notes', () => {
    const linked = status('missing', 'foreign', { problem: 'bin_dir_linked', dir_on_path: false });
    expect(terminalCommandsView(linked)).toEqual({
      on: true,
      notes: [
        '~/.local or ~/.local/bin is a link, so the terminal commands are not written there.',
      ],
    });
  });

  it('names another Node manager only while CK Dev has a node command', () => {
    expect(nodeManagerNote([])).toBeNull();
    const note = nodeManagerNote(['nvm', 'volta']);
    expect(note).toBe(
      'nvm and Volta are on this computer: in a terminal where one is loaded, its node comes first. CK Dev changes nothing.',
    );
    const withNode = status('ours', 'ours', { tools: [{ tool: 'node', state: 'ours' }] });
    expect(terminalCommandsView(withNode, ['nvm', 'volta']).notes).toEqual([note]);
    expect(terminalCommandsView(status('ours', 'ours'), ['nvm']).notes).toEqual([]);
  });

  it('says nothing while the switch is off', () => {
    const off = status('missing', 'foreign', { enabled: false, dir_on_path: false });
    expect(terminalCommandsView(off)).toEqual({ on: false, notes: [] });
  });
});

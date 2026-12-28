import { describe, expect, it } from 'vitest';
import type { ShimState, ShimsStatus } from '../bridge';
import { shimsView } from './shimsView';

const DIR = '/home/you/.local/bin';

function status(php: ShimState, composer: ShimState, over: Partial<ShimsStatus> = {}) {
  return {
    dir: DIR,
    dir_on_path: true,
    first_php: `${DIR}/php`,
    tools: [
      { tool: 'php' as const, state: php },
      { tool: 'composer' as const, state: composer },
    ],
    ...over,
  };
}

const OFF_PATH = '~/.local/bin is not on your PATH yet. Log out and back in, or add it yourself.';

describe('shimsView', () => {
  it('is on while at least one command is ours', () => {
    expect(shimsView(status('ours', 'ours'))).toEqual({ on: true, notes: [] });
    expect(shimsView(status('ours', 'foreign'))).toEqual({
      on: true,
      notes: ['composer: your own file is there, left alone'],
    });
    expect(shimsView(status('foreign', 'foreign')).on).toBe(false);
    expect(shimsView(status('missing', 'missing', { first_php: '/usr/bin/php' }))).toEqual({
      on: false,
      notes: [],
    });
  });

  it('names a missing PATH entry and the php that comes before ours', () => {
    const shadowed = status('ours', 'ours', { dir_on_path: false, first_php: '/usr/bin/php' });
    expect(shimsView(shadowed).notes).toEqual([OFF_PATH, 'php runs /usr/bin/php first']);
    expect(shimsView(status('ours', 'ours', { first_php: null })).notes).toEqual([]);
  });
});

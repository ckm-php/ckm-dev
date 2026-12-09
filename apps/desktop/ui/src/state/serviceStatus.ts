import type { Status } from '../components';

/** A core service state as the pill's status. `stopping` shows as in-between, like `starting`. */
export function toStatus(state: string): Status {
  switch (state) {
    case 'running':
    case 'stopped':
    case 'starting':
    case 'failed':
      return state;
    case 'stopping':
      return 'starting';
    default:
      return 'unknown';
  }
}

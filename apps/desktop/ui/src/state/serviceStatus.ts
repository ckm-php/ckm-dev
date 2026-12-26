import type { ServiceInfo } from '../bridge';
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

/**
 * A service's pill, with what restart on crash makes of its state: a `failed` service whose
 * restart waits is Restarting, one that was restarted and failed again with none waiting is
 * Crashed, and one restarted since the user last started it says how often. No service at all
 * reads as stopped.
 */
export function servicePill(
  service: Pick<ServiceInfo, 'state' | 'restarts' | 'restart_at'> | null | undefined,
): { status: Status; label?: string } {
  const state = service?.state ?? 'stopped';
  const restarts = service?.restarts ?? 0;
  if (state === 'failed' && service?.restart_at) return { status: 'starting', label: 'Restarting' };
  if (state === 'failed' && restarts > 0) return { status: 'failed', label: 'Crashed' };
  const status = toStatus(state);
  if (restarts === 0 || status === 'unknown') return { status };
  const base = state.charAt(0).toUpperCase() + state.slice(1);
  const times = restarts === 1 ? 'once' : `${restarts} times`;
  return { status, label: `${base} (restarted ${times})` };
}

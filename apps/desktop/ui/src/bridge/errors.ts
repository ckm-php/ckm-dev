/** One rejected bridge call, as Tauri delivers it: the core's
 * `{code, message}` error body (a rewrite save adds `unchanged`). */
export interface BridgeFailure {
  code: string;
  message: string;
}

/** The message to show the user for a rejected bridge call, whatever
 * actually crossed the bridge. */
export function errorMessage(reason: unknown): string {
  if (typeof reason === 'object' && reason !== null && 'message' in reason) {
    const message = (reason as BridgeFailure).message;
    if (typeof message === 'string' && message.length > 0) {
      return message;
    }
  }
  return 'The app core could not be reached.';
}

/** Whether the core marked a rejected save as refused before anything was
 * written. */
export function nothingChanged(reason: unknown): boolean {
  return (
    typeof reason === 'object' &&
    reason !== null &&
    'unchanged' in reason &&
    reason.unchanged === true
  );
}

/** Whether a service in this state can be started. */
export function canStart(state: string): boolean {
  return state === 'stopped' || state === 'failed';
}

/** Whether a service in this state can be stopped. */
export function canStop(state: string): boolean {
  return state === 'running' || state === 'starting';
}

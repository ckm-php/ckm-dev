import { errorMessage } from '../bridge/errors';

/** A rejected bridge call, ready to show: one short line, plus the full text behind "Details". */
export interface MappedError {
  text: string;
  details: string;
}

/** The short line for each stable core error code (`ck_core::ErrorCode`, snake_case). */
const SHORT_TEXT: Record<string, string> = {
  supervisor_unavailable: 'The CK Dev engine is not running.',
  unknown_service: 'That service is not known to CK Dev.',
  port_in_use: 'A port this service needs is already in use.',
  start_failed: 'The service could not start.',
  stop_failed: 'The service could not stop.',
  busy: 'CK Dev is busy with another action; try again in a moment.',
  version_mismatch: 'The CK Dev engine is a different version; restart it.',
};

const MAX_SHORT = 120;

/** The user never reads the internal name of the engine. */
function plainWords(text: string): string {
  return text
    .replace(/\bthe supervisor\b/gi, 'the CK Dev engine')
    .replace(/\bsupervisor\b/gi, 'CK Dev engine');
}

/** The message's first clause, cut at a sentence end or `; `, and kept short. */
function firstClause(message: string): string {
  const cut = message.split(/(?<=\.)\s|;\s/)[0] ?? message;
  const trimmed = cut.length > MAX_SHORT ? `${cut.slice(0, MAX_SHORT - 1).trimEnd()}…` : cut;
  const sentence = trimmed.charAt(0).toUpperCase() + trimmed.slice(1);
  return /[.…!?]$/.test(sentence) ? sentence : `${sentence}.`;
}

/** How the core's "needs a newer PHP" refusal of Adminer starts: it is shown whole. */
const ADMINER_NEEDS_PHP = 'Adminer needs PHP ';

/** Maps whatever a bridge call rejected with to a short text and the full details. */
export function mapError(reason: unknown): MappedError {
  const details = plainWords(errorMessage(reason));
  const code =
    typeof reason === 'object' && reason !== null && 'code' in reason
      ? (reason as { code: unknown }).code
      : undefined;
  const known = typeof code === 'string' ? SHORT_TEXT[code] : undefined;
  if (details.startsWith(ADMINER_NEEDS_PHP)) return { text: details, details };
  return { text: known ?? firstClause(details), details };
}

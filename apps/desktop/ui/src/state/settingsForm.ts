import type {
  ExtensionChoices,
  FpmMode,
  FpmSettings,
  MysqlSettings,
  NginxSettings,
  PhpErrorReporting,
  PhpExtensionInfo,
  PhpIniSettings,
  PhpSettings,
} from '../bridge';

/**
 * The runtime dialog's settings forms: drafts as the inputs hold them, the checks and the
 * settings a save sends. The checks mirror `ck_core::php_settings` and
 * `ck_core::service_settings`, which stay the authority: the window only checks early so the
 * user sees a problem before pressing Save.
 *
 * A number or text field holds its text, and `''` means "not set". A switch or choice holds
 * `undefined` for "not set": it shows the default, and picking the default unsets it again
 * (only what the user set is stored and rendered).
 */

/** A whole-number field's range and unit. */
export interface NumberRule {
  min: number;
  max: number;
  /** `MB`, `s` or `''`. */
  unit: string;
  /** -1 ("no limit") is allowed too. */
  noLimit?: boolean;
}

/** Each field's problem, by field; an empty object when the form is valid. */
type Problems<K extends string> = Partial<Record<K, string>>;

type Rules = Record<string, NumberRule>;
type NumberDraft<R extends Rules> = Record<keyof R & string, string>;

export const PHP_INI_RULES = {
  memory_limit_mb: { min: 16, max: 65_536, unit: 'MB', noLimit: true },
  upload_max_filesize_mb: { min: 1, max: 65_536, unit: 'MB' },
  post_max_size_mb: { min: 1, max: 65_536, unit: 'MB' },
  max_execution_time: { min: 0, max: 86_400, unit: 's' },
  max_input_time: { min: 0, max: 86_400, unit: 's' },
  max_input_vars: { min: 1, max: 1_000_000, unit: '' },
} as const satisfies Rules;

export const FPM_RULES = {
  max_children: { min: 1, max: 1_024, unit: '' },
  start_servers: { min: 1, max: 1_024, unit: '' },
  min_spare_servers: { min: 1, max: 1_024, unit: '' },
  max_spare_servers: { min: 1, max: 1_024, unit: '' },
  request_terminate_timeout: { min: 0, max: 86_400, unit: 's' },
} as const satisfies Rules;

export const NGINX_RULES = {
  client_max_body_size_mb: { min: 1, max: 65_536, unit: 'MB' },
  keepalive_timeout: { min: 0, max: 3_600, unit: 's' },
} as const satisfies Rules;

export const MYSQL_RULES = {
  max_connections: { min: 1, max: 100_000, unit: '' },
  innodb_buffer_pool_size_mb: { min: 16, max: 65_536, unit: 'MB' },
  max_allowed_packet_mb: { min: 1, max: 1_024, unit: 'MB' },
} as const satisfies Rules;

/** The largest Additional directives text, in UTF-8 bytes. */
export const MAX_DIRECTIVES_BYTES = 8 * 1024;

const MAX_TIMEZONE = 64;

/** The stored key order, so equal settings serialise the same. */
const INI_KEYS = [
  'memory_limit_mb',
  'upload_max_filesize_mb',
  'post_max_size_mb',
  'max_execution_time',
  'max_input_time',
  'max_input_vars',
  'display_errors',
  'short_open_tag',
  'opcache_enable',
  'error_reporting',
  'date_timezone',
] as const satisfies readonly (keyof PhpIniSettings)[];

const FPM_KEYS = [
  'pm',
  'max_children',
  'start_servers',
  'min_spare_servers',
  'max_spare_servers',
  'request_terminate_timeout',
] as const satisfies readonly (keyof FpmSettings)[];

// ---------- numbers ----------

/** `''` is not set (undefined); null is not a whole number. */
function parseWhole(text: string): number | undefined | null {
  const trimmed = text.trim();
  if (trimmed === '') return undefined;
  return /^-?\d+$/.test(trimmed) ? Number(trimmed) : null;
}

/** The range a hint shows: `16–65536 MB, or -1 for no limit`. */
export function rangeText(rule: NumberRule): string {
  const range = `${rule.min}–${rule.max}${rule.unit ? ` ${rule.unit}` : ''}`;
  return rule.noLimit ? `${range}, or -1 for no limit` : range;
}

/** Why a number field's text is refused, or null (an empty field is fine: not set). */
export function numberProblem(text: string, rule: NumberRule): string | null {
  const value = parseWhole(text);
  if (value === undefined) return null;
  if (value === null) return 'Enter a whole number.';
  if (rule.noLimit && value === -1) return null;
  return value < rule.min || value > rule.max ? `Use ${rangeText(rule)}.` : null;
}

/** The value a field takes: what was typed, or the default when it is empty or not a number. */
function effective(text: string, fallback: number | undefined): number | undefined {
  return parseWhole(text) ?? fallback;
}

function numbersDraft<R extends Rules>(rules: R, values: object | undefined): NumberDraft<R> {
  const draft = {} as Record<string, string>;
  for (const key of Object.keys(rules)) {
    const value = (values as Record<string, unknown> | undefined)?.[key];
    draft[key] = typeof value === 'number' ? String(value) : '';
  }
  return draft as NumberDraft<R>;
}

function numbersOut<R extends Rules>(rules: R, draft: NumberDraft<R>): Record<string, number> {
  const out: Record<string, number> = {};
  for (const key of Object.keys(rules) as (keyof R & string)[]) {
    const value = parseWhole(draft[key]);
    if (typeof value === 'number') out[key] = value;
  }
  return out;
}

function rangeProblems<R extends Rules>(
  rules: R,
  draft: NumberDraft<R>,
): Problems<keyof R & string> {
  const problems: Problems<keyof R & string> = {};
  for (const key of Object.keys(rules) as (keyof R & string)[]) {
    const problem = numberProblem(draft[key], rules[key]);
    if (problem) problems[key] = problem;
  }
  return problems;
}

/** Copies the defined fields of `value` in `keys` order; undefined when none is defined. */
function pick<T extends object>(value: T | undefined, keys: readonly (keyof T)[]): T | undefined {
  if (!value) return undefined;
  const out = {} as T;
  let any = false;
  for (const key of keys) {
    if (value[key] !== undefined) {
      out[key] = value[key];
      any = true;
    }
  }
  return any ? out : undefined;
}

// ---------- PHP: canonical settings ----------

/** One PHP line's settings with unset fields and empty parts left out, in the stored order. */
function canonicalPhp(settings: PhpSettings): PhpSettings {
  const out: PhpSettings = {};
  const ini = pick(settings.ini, INI_KEYS);
  if (ini) out.ini = ini;
  const fpm = pick(settings.fpm, FPM_KEYS);
  if (fpm) out.fpm = fpm;
  const enable = [...(settings.extensions?.enable ?? [])].sort();
  const disable = [...(settings.extensions?.disable ?? [])].sort();
  if (enable.length > 0 || disable.length > 0) {
    const extensions: ExtensionChoices = {};
    if (enable.length > 0) extensions.enable = enable;
    if (disable.length > 0) extensions.disable = disable;
    out.extensions = extensions;
  }
  if (settings.directives) out.directives = settings.directives;
  return out;
}

// ---------- PHP: php.ini and Additional directives ----------

export type PhpIniNumber = keyof typeof PHP_INI_RULES;

export interface PhpIniDraft extends NumberDraft<typeof PHP_INI_RULES> {
  date_timezone: string;
  display_errors: boolean | undefined;
  short_open_tag: boolean | undefined;
  opcache_enable: boolean | undefined;
  error_reporting: PhpErrorReporting | undefined;
  directives: string;
}

export function phpIniDraft(settings: PhpSettings): PhpIniDraft {
  const ini = settings.ini ?? {};
  return {
    ...numbersDraft(PHP_INI_RULES, ini),
    date_timezone: ini.date_timezone ?? '',
    display_errors: ini.display_errors,
    short_open_tag: ini.short_open_tag,
    opcache_enable: ini.opcache_enable,
    error_reporting: ini.error_reporting,
    directives: settings.directives ?? '',
  };
}

/** Why a `date.timezone` is refused: 1–64 of `A-Z a-z 0-9 _ + - /`, starting with a letter. */
export function timezoneProblem(zone: string): string | null {
  const trimmed = zone.trim();
  if (trimmed === '') return null;
  const wellFormed =
    trimmed.length <= MAX_TIMEZONE &&
    /^[A-Za-z][A-Za-z0-9_+\-/]*$/.test(trimmed) &&
    trimmed.split('/').every((part) => part !== '' && part !== '..');
  return wellFormed ? null : 'Use a timezone name such as UTC or Asia/Yangon.';
}

const QUOTE_OPEN = 'a quote is not closed on the same line';
const DOLLAR = "'$' is allowed only inside double quotes, and '${' only as ${NAME}";

/**
 * Why PHP's ini scanner might not end the value on its line, or null, as the core's
 * `value_problem`: every `"…"` and `'…'` closes, read left to right; a `"` inside `'…'` and a `\`
 * before a `"` are refused; `$` only inside double quotes (elsewhere PHP reads the next character,
 * even a quote, as plain text), and there `${` only as `${NAME}`. A trailing `; …` comment is held
 * to the same rules.
 */
function valueProblem(value: string): string | null {
  let open: string | null = null;
  let previous: string | null = null;
  const chars = [...value];
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i];
    if (c === '"' && previous === '\\') return QUOTE_OPEN;
    if (c === '$') {
      if (open !== '"') return DOLLAR;
      if (chars[i + 1] === '{') {
        const close = chars.indexOf('}', i + 2);
        if (close < 0 || !/^[A-Za-z0-9_]+$/.test(chars.slice(i + 2, close).join(''))) {
          return DOLLAR;
        }
        i = close;
        previous = '}';
        continue;
      }
    }
    if (open === null) {
      if (c === '"' || c === "'") open = c;
    } else if (open === "'" && c === '"') {
      return QUOTE_OPEN;
    } else if (c === open) {
      open = null;
    }
    previous = c;
  }
  return open === null ? null : QUOTE_OPEN;
}

const CONTROL = /\p{Cc}/u;

/** Why the Additional directives are refused: the first bad line, or the size. */
export function directivesProblem(text: string): string | null {
  const bytes = new TextEncoder().encode(text).length;
  if (bytes > MAX_DIRECTIVES_BYTES) {
    return `${bytes} bytes is over the ${MAX_DIRECTIVES_BYTES}-byte limit.`;
  }
  const lines = text.split('\n');
  for (const [index, raw] of lines.entries()) {
    const refuse = (why: string) => `Line ${index + 1}: ${why}.`;
    const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    if ([...line].some((c) => c !== '\t' && CONTROL.test(c))) {
      return refuse('holds a control character');
    }
    const trimmed = line.trim();
    if (trimmed === '') continue;
    if (trimmed.startsWith('[')) return refuse('sections are not allowed');
    const equals = trimmed.indexOf('=');
    if (equals < 0) return refuse('use key = value');
    const key = trimmed.slice(0, equals).trim();
    if (!/^[A-Za-z][A-Za-z0-9_.]{0,63}$/.test(key)) {
      return refuse('the key must be letters, digits, _ and ., starting with a letter');
    }
    const lower = key.toLowerCase();
    if (lower === 'extension' || lower === 'zend_extension') {
      return refuse('turn extensions on and off in the Extensions tab');
    }
    const valueWhy = valueProblem(trimmed.slice(equals + 1));
    if (valueWhy) return refuse(valueWhy);
  }
  return null;
}

export function phpIniProblems(
  draft: PhpIniDraft,
  defaults: PhpIniSettings,
): Problems<keyof PhpIniDraft> {
  const problems: Problems<keyof PhpIniDraft> = rangeProblems(PHP_INI_RULES, draft);
  if (!problems.upload_max_filesize_mb && !problems.post_max_size_mb) {
    const upload = effective(draft.upload_max_filesize_mb, defaults.upload_max_filesize_mb);
    const post = effective(draft.post_max_size_mb, defaults.post_max_size_mb);
    if (upload !== undefined && post !== undefined && post < upload) {
      problems.post_max_size_mb = `Must be at least the upload size (${upload} MB).`;
    }
  }
  const zone = timezoneProblem(draft.date_timezone);
  if (zone) problems.date_timezone = zone;
  const directives = directivesProblem(draft.directives);
  if (directives) problems.directives = directives;
  return problems;
}

/** `settings` with its php.ini and Additional directives taken from the draft; the rest kept. */
export function withPhpIni(settings: PhpSettings, draft: PhpIniDraft): PhpSettings {
  const zone = draft.date_timezone.trim();
  const ini: PhpIniSettings = {
    ...numbersOut(PHP_INI_RULES, draft),
    display_errors: draft.display_errors,
    short_open_tag: draft.short_open_tag,
    opcache_enable: draft.opcache_enable,
    error_reporting: draft.error_reporting,
    date_timezone: zone === '' ? undefined : zone,
  };
  return canonicalPhp({ ...settings, ini, directives: draft.directives });
}

// ---------- PHP: the FPM pool ----------

export interface FpmDraft extends NumberDraft<typeof FPM_RULES> {
  pm: FpmMode | undefined;
}

export function fpmDraft(settings: PhpSettings): FpmDraft {
  return { ...numbersDraft(FPM_RULES, settings.fpm), pm: settings.fpm?.pm };
}

/** The ranges, then FPM's own order under `dynamic`: min spare ≤ start ≤ max spare ≤ children. */
export function fpmProblems(draft: FpmDraft, defaults: FpmSettings): Problems<keyof FpmDraft> {
  const problems: Problems<keyof FpmDraft> = rangeProblems(FPM_RULES, draft);
  if (Object.keys(problems).length > 0 || (draft.pm ?? defaults.pm) !== 'dynamic') {
    return problems;
  }
  const children = effective(draft.max_children, defaults.max_children) ?? 0;
  const start = effective(draft.start_servers, defaults.start_servers) ?? 0;
  const min = effective(draft.min_spare_servers, defaults.min_spare_servers) ?? 0;
  const max = effective(draft.max_spare_servers, defaults.max_spare_servers) ?? 0;
  if (max > children) {
    problems.max_spare_servers = `Must be at most the max children (${children}).`;
  } else if (min > max) {
    problems.min_spare_servers = `Must be at most the max spare servers (${max}).`;
  } else if (start < min || start > max) {
    problems.start_servers = `Must be within the spare servers (${min}–${max}).`;
  }
  return problems;
}

/** `settings` with its FPM pool taken from the draft; the rest kept. */
export function withFpm(settings: PhpSettings, draft: FpmDraft): PhpSettings {
  return canonicalPhp({
    ...settings,
    fpm: { pm: draft.pm, ...numbersOut(FPM_RULES, draft) },
  });
}

// ---------- PHP: extensions ----------

/** Each extension's switch, by name: on when the line loads it. */
export function extensionsDraft(extensions: readonly PhpExtensionInfo[]): Record<string, boolean> {
  return Object.fromEntries(extensions.map((ext) => [ext.name, ext.enabled]));
}

/**
 * `settings` with its extension choices taken from the switches, against the build's defaults:
 * a default extension switched off is disabled, an optional one switched on is enabled.
 */
export function withExtensions(
  settings: PhpSettings,
  extensions: readonly PhpExtensionInfo[],
  draft: Record<string, boolean>,
): PhpSettings {
  const enable = extensions
    .filter((ext) => ext.class === 'optional' && draft[ext.name])
    .map((ext) => ext.name);
  const disable = extensions
    .filter((ext) => ext.class === 'default' && draft[ext.name] === false)
    .map((ext) => ext.name);
  return canonicalPhp({ ...settings, extensions: { enable, disable } });
}

// ---------- Nginx and MySQL ----------

export type NginxDraft = NumberDraft<typeof NGINX_RULES>;

export function nginxDraft(settings: NginxSettings): NginxDraft {
  return numbersDraft(NGINX_RULES, settings);
}

export function nginxProblems(draft: NginxDraft): Problems<keyof NginxDraft> {
  return rangeProblems(NGINX_RULES, draft);
}

export function nginxSettings(draft: NginxDraft): NginxSettings {
  return numbersOut(NGINX_RULES, draft);
}

export type MysqlDraft = NumberDraft<typeof MYSQL_RULES>;

export function mysqlDraft(settings: MysqlSettings): MysqlDraft {
  return numbersDraft(MYSQL_RULES, settings);
}

export function mysqlProblems(draft: MysqlDraft): Problems<keyof MysqlDraft> {
  return rangeProblems(MYSQL_RULES, draft);
}

export function mysqlSettings(draft: MysqlDraft): MysqlSettings {
  return numbersOut(MYSQL_RULES, draft);
}

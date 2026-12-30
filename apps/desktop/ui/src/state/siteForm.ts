import type {
  FolderReason,
  RewriteId,
  RewritePreset,
  RewritePresetId,
  SiteDetect,
  SiteRewrite,
} from '../bridge';

/**
 * The site forms' helpers: a site name from the chosen folder, the name
 * check, the running-directory choices and path rule, the PHP choices and
 * the URL rewrite draft. The name and
 * running-directory rules mirror `ck_core::site`, which stays the authority: the window only
 * checks early so the user sees the problem before saving.
 */

const MAX_SLUG = 63;

/** Folder names that are a project's web root, not its name (`myapp/public` is `myapp`). */
const WEB_ROOT_NAMES = new Set(['public', 'public_html', 'web', 'www', 'htdocs', 'webroot']);

/** Why a name is refused, or null when the core would accept it. */
export function slugProblem(slug: string): string | null {
  if (slug.length === 0) {
    return 'Give the site a name.';
  }
  if (slug.length > MAX_SLUG) {
    return 'The name is longer than 63 characters.';
  }
  if (!/^[a-z0-9-]+$/.test(slug)) {
    return 'Use only a-z, 0-9 and -.';
  }
  if (slug.startsWith('-') || slug.endsWith('-')) {
    return 'The name cannot start or end with -.';
  }
  if (slug === 'localhost') {
    return 'The name localhost is reserved.';
  }
  return null;
}

/** Turns any text into a name the core accepts, or `''` when nothing usable is left. */
export function toSlug(text: string): string {
  const slug = text
    .normalize('NFKD')
    .replace(/[̀-ͯ]/g, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, MAX_SLUG)
    .replace(/-+$/, '');
  return slugProblem(slug) === null ? slug : '';
}

/**
 * The site name a chosen folder suggests: its last folder name, or the one
 * above it when the last is a web root such as `public`.
 */
export function slugFromFolder(path: string): string {
  const parts = path.split(/[/\\]+/).filter((part) => part.length > 0);
  let name = parts[parts.length - 1] ?? '';
  if (WEB_ROOT_NAMES.has(name.toLowerCase()) && parts.length > 1) {
    name = parts[parts.length - 2];
  }
  return toSlug(name);
}

/** The PHP line of a version: `8.5.13-ck1` is `8.5`. */
export function phpLineOf(version: string): string {
  return version.split('.').slice(0, 2).join('.');
}

/** Orders PHP lines newest first: `8.10` comes before `8.9`. */
function newestLineFirst(a: string, b: string): number {
  const [majorA = 0, minorA = 0] = a.split('.').map(Number);
  const [majorB = 0, minorB = 0] = b.split('.').map(Number);
  return majorB - majorA || minorB - minorA;
}

export interface PhpChoice {
  line: string;
  label: string;
  /** False when choosing it makes Add install the line first. */
  installed: boolean;
}

/**
 * The PHP version select's options, newest first: every installed line,
 * then each line the catalog offers that is not installed yet, marked so the
 * user knows Add installs it.
 */
export function phpChoices(installedLines: string[], catalogLines: string[]): PhpChoice[] {
  const installed = new Set(installedLines);
  const all = [...new Set([...installedLines, ...catalogLines])].sort(newestLineFirst);
  return all.map((line) =>
    installed.has(line)
      ? { line, label: `PHP ${line}`, installed: true }
      : { line, label: `PHP ${line} (will be installed)`, installed: false },
  );
}

/** The choice the form starts on: the newest installed line, else the newest offered. */
export function defaultPhpLine(choices: PhpChoice[]): string {
  return (choices.find((choice) => choice.installed) ?? choices[0])?.line ?? '';
}

/**
 * The Node version select's options: None, then each installed major, newest first. The site's
 * own major is offered even when it is not installed, so the select shows what is stored.
 */
export function nodeChoices(
  installedMajors: readonly string[],
  current: string | null,
): { value: string; label: string }[] {
  const installed = new Set(installedMajors);
  const majors = new Set(installed);
  if (current !== null) majors.add(current);
  return [
    { value: '', label: 'None' },
    ...[...majors]
      .sort((a, b) => Number(b) - Number(a))
      .map((major) => ({
        value: major,
        label: installed.has(major) ? `Node ${major}` : `Node ${major} (not installed)`,
      })),
  ];
}

export interface RunningDirChoice {
  /** The running directory, `/`-separated; `''` is the site directory itself. */
  value: string;
  label: string;
}

/**
 * The running-directory select: the site directory itself, then its first-level subfolders.
 * `current` is always offered, so a nested or missing running directory is never lost on Save.
 */
export function runningDirChoices(
  subfolders: readonly string[],
  current: string,
): RunningDirChoice[] {
  const values = [...subfolders];
  if (current !== '' && !values.includes(current)) values.push(current);
  return ['', ...values].map((value) => ({ value, label: `/${value}` }));
}

/** A typed running directory as the store holds it: no outer `/`, so `/` is `''`. */
export function toWebDir(typed: string): string {
  return typed
    .trim()
    .replace(/^\//, '')
    .replace(/(?<=.)\/$/, '');
}

/** Why the core would refuse a stored running directory, or null when it would not. */
export function webDirProblem(webDir: string): string | null {
  if (webDir === '') return null;
  if (/\p{Cc}/u.test(webDir)) return 'The path holds a control character.';
  if (webDir.includes('\\')) return 'Separate folders with /, not \\.';
  if (webDir.includes('$')) return 'Nginx cannot serve a folder with $ in its name.';
  if (webDir.split('/').some((part) => part === '' || part === '.' || part === '..')) {
    return 'Name folders inside the site directory, without //, . or ..';
  }
  return null;
}

/** What the Add site form preselects from a detect: the suggested running directory and routing. */
export function detectedChoice(detect: SiteDetect | null): {
  webDir: string;
  rewrite: RewritePresetId;
} {
  return detect === null
    ? { webDir: '', rewrite: 'clean_urls' }
    : { webDir: detect.web_dir ?? '', rewrite: detect.rewrite };
}

/** The URL rewrite tab's draft: the select, the rules box, and what Reset brings back. */
export interface RewriteDraft extends SiteRewrite {
  /** The preset last chosen, or the stored rewrite while none was. */
  base: SiteRewrite;
}

export function rewriteDraft(stored: SiteRewrite): RewriteDraft {
  return { ...stored, base: stored };
}

/**
 * A preset fills the box with its text. Custom brings back the stored custom rules, or keeps
 * the text there to edit from when none are stored.
 */
export function chooseRewrite(
  draft: RewriteDraft,
  id: RewriteId,
  presets: readonly RewritePreset[],
  stored: SiteRewrite,
): RewriteDraft {
  const found = presets.find((preset) => preset.id === id);
  if (!found) {
    return stored.preset === 'custom' ? rewriteDraft(stored) : { ...draft, preset: 'custom' };
  }
  const chosen: SiteRewrite = { preset: found.id, rules: found.rules };
  return { ...chosen, base: chosen };
}

export function editRewrite(draft: RewriteDraft, rules: string): RewriteDraft {
  return { ...draft, preset: 'custom', rules };
}

export function resetRewrite(draft: RewriteDraft): RewriteDraft {
  return rewriteDraft(draft.base);
}

/** Whether the draft says something else than `from`; only Custom's text counts. */
export function rewriteDiffers(draft: SiteRewrite, from: SiteRewrite): boolean {
  return draft.preset !== from.preset || (draft.preset === 'custom' && draft.rules !== from.rules);
}

/** What Save sends: the core takes rules for Custom only. */
export function rewriteRequest(draft: SiteRewrite): { preset: RewriteId; rules: string | null } {
  return { preset: draft.preset, rules: draft.preset === 'custom' ? draft.rules : null };
}

/** The preset's name as the select and the Overview show it; empty until the presets arrive. */
export function rewriteLabel(id: RewriteId, presets: readonly RewritePreset[]): string {
  if (id === 'custom') return 'Custom';
  return presets.find((preset) => preset.id === id)?.label ?? '';
}

/**
 * The one-click fix for a site directory that is itself a web root (`myapp/public` served as
 * is): its parent as the site directory and its name as the running directory. Null when the
 * site already has a running directory, the folder has another name, or it has no parent.
 */
export function parentSuggestion(
  root: string,
  webDir: string,
): { root: string; webDir: string } | null {
  if (webDir !== '') return null;
  const trimmed = root.replace(/[/\\]+$/, '');
  const cut = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
  if (cut < 0) return null;
  const name = trimmed.slice(cut + 1);
  const parent = trimmed.slice(0, cut);
  // `/public` and `C:\public` have no parent folder to move up to.
  if (!WEB_ROOT_NAMES.has(name.toLowerCase()) || parent === '' || /^[A-Za-z]:$/.test(parent)) {
    return null;
  }
  return { root: parent, webDir: name };
}

const FOLDER_TEXT: Record<FolderReason, { label: string; detail: string }> = {
  missing: { label: 'Folder missing', detail: 'is gone, so the site answers 503.' },
  links_outside: {
    label: 'Folder links outside itself',
    detail: 'leads outside the site directory through a link, so the site answers 503.',
  },
  inside_data: {
    label: "Folder is inside CK Dev's data",
    detail: "is at, inside or around CK Dev's data folder, so the site answers 503.",
  },
  dollar: {
    label: 'Folder path has a $',
    detail: 'has a $ in its path, which Nginx cannot serve, so the site answers 503.',
  },
};

/**
 * Why a site's folder is not served, as a short label for the site list and a sentence after
 * the folder's path for the site page. Null while the site is served. An app core that sends
 * no reason reads as a missing folder.
 */
export function folderProblemText(site: {
  folder_missing: boolean;
  folder_reason?: FolderReason | null;
}): { label: string; detail: string } | null {
  if (!site.folder_missing) return null;
  return FOLDER_TEXT[site.folder_reason ?? 'missing'];
}

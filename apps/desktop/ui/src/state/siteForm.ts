import type {
  FolderReason,
  RewriteId,
  RewritePreset,
  RewritePresetId,
  SiteDetect,
  SiteRewrite,
} from '../bridge';

/**
 * Site form helpers. The name and running-directory rules mirror `ck_core::site`, which is the
 * authority; the window only checks early.
 */

const MAX_SLUG = 63;

/** `myapp/public` is named `myapp`. */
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

function toSlug(text: string): string {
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

/** A web root such as `public` takes its parent's name. */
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

/** `8.10` comes before `8.9`. */
function newestLineFirst(a: string, b: string): number {
  const [majorA = 0, minorA = 0] = a.split('.').map(Number);
  const [majorB = 0, minorB = 0] = b.split('.').map(Number);
  return majorB - majorA || minorB - minorA;
}

export interface PhpChoice {
  line: string;
  label: string;
  /** Add installs the line first. */
  installed: boolean;
}

/** Installed lines and then catalog lines, newest first. */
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

/** The site's own major is offered even when not installed. */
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
  /** Empty is the site directory. */
  value: string;
  label: string;
}

/** `current` is always offered, so Save never loses it. */
export function runningDirChoices(
  subfolders: readonly string[],
  current: string,
): RunningDirChoice[] {
  const values = [...subfolders];
  if (current !== '' && !values.includes(current)) values.push(current);
  return ['', ...values].map((value) => ({ value, label: `/${value}` }));
}

/** `/` is stored as `''`. */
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
  /** The preset last chosen, else the stored one. */
  base: SiteRewrite;
}

export function rewriteDraft(stored: SiteRewrite): RewriteDraft {
  return { ...stored, base: stored };
}

/** Custom restores the stored rules, else keeps the text. */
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

/** Only Custom's text counts. */
export function rewriteDiffers(draft: SiteRewrite, from: SiteRewrite): boolean {
  return draft.preset !== from.preset || (draft.preset === 'custom' && draft.rules !== from.rules);
}

/** Rules are sent for Custom only. */
export function rewriteRequest(draft: SiteRewrite): { preset: RewriteId; rules: string | null } {
  return { preset: draft.preset, rules: draft.preset === 'custom' ? draft.rules : null };
}

/** The preset's name as the select and the Overview show it; empty until the presets arrive. */
export function rewriteLabel(id: RewriteId, presets: readonly RewritePreset[]): string {
  if (id === 'custom') return 'Custom';
  return presets.find((preset) => preset.id === id)?.label ?? '';
}

/** One-click fix when the site directory is a web root: use its parent. */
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
  // Top-level folders have no parent.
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

/** An app core with no reason reads as a missing folder. */
export function folderProblemText(site: {
  folder_missing: boolean;
  folder_reason?: FolderReason | null;
}): { label: string; detail: string } | null {
  if (!site.folder_missing) return null;
  return FOLDER_TEXT[site.folder_reason ?? 'missing'];
}

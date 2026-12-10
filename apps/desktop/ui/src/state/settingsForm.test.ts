import { describe, expect, test } from 'vitest';
import type { PhpExtensionInfo, PhpSettings } from '../bridge';
import {
  directivesProblem,
  fpmDraft,
  fpmProblems,
  MAX_DIRECTIVES_BYTES,
  numberProblem,
  PHP_INI_RULES,
  phpIniDraft,
  phpIniProblems,
  timezoneProblem,
  withExtensions,
  withFpm,
  withPhpIni,
} from './settingsForm';

const INI_DEFAULTS = { upload_max_filesize_mb: 2, post_max_size_mb: 8 };
const FPM_DEFAULTS = {
  pm: 'dynamic' as const,
  max_children: 5,
  start_servers: 2,
  min_spare_servers: 1,
  max_spare_servers: 3,
};

describe('php.ini checks', () => {
  test('a number is whole and in range; memory also takes -1; empty is not set', () => {
    const memory = PHP_INI_RULES.memory_limit_mb;
    expect(numberProblem('', memory)).toBeNull();
    expect(numberProblem('-1', memory)).toBeNull();
    expect(numberProblem(' 256 ', memory)).toBeNull();
    expect(numberProblem('15', memory)).toBe('Use 16–65536 MB, or -1 for no limit.');
    expect(numberProblem('1.5', memory)).toBe('Enter a whole number.');
    expect(numberProblem('-1', PHP_INI_RULES.max_execution_time)).toBe('Use 0–86400 s.');
  });

  test('post_max_size is at least the upload size, unset fields counting as the defaults', () => {
    const draft = phpIniDraft({ ini: { upload_max_filesize_mb: 64 } });
    expect(phpIniProblems(draft, INI_DEFAULTS).post_max_size_mb).toBe(
      'Must be at least the upload size (64 MB).',
    );
    expect(phpIniProblems({ ...draft, post_max_size_mb: '64' }, INI_DEFAULTS)).toEqual({});
  });

  test('the timezone shape', () => {
    for (const zone of ['UTC', 'Asia/Yangon', 'America/Argentina/Buenos_Aires', 'Etc/GMT+5', '']) {
      expect(timezoneProblem(zone), zone).toBeNull();
    }
    for (const zone of ['UTC\ndisplay_errors=1', 'Asia/../x', '"UTC"', '1UTC', 'Asia//x']) {
      expect(timezoneProblem(zone), zone).not.toBeNull();
    }
  });

  test('the directives take only plain key = value lines, as the core does', () => {
    for (const text of [
      '',
      'opcache.jit = tracing\n\nsession.save_path = "/tmp/x"\r\n',
      'xdebug.mode=debug\n  ',
      "error_log = 'a b'\tdisplay_startup_errors = 1",
      'extension_dir = /elsewhere',
      `x = "it's" ; and 'that'`,
      'x = 1 ; a trailing comment',
      'x = "${HOME}/bin"',
      'x = "cost $5"',
    ]) {
      expect(directivesProblem(text), text).toBeNull();
    }
    for (const text of [
      '[PHP]',
      'memory_limit = 1G\n[HOST=x.test]',
      'extension=redis',
      '  Zend_Extension = /tmp/evil.so',
      'EXTENSION = x',
      'no equals sign',
      '= value',
      '1key = x',
      'a b = c',
      '" extension = x',
      'include_path = "open',
      "x = it's",
      `x = '"' "`,
      'x = "a\\" b',
      `x = 'a"b'`,
      'x = 1\u0000',
      'x = 1\ry = 2',
      // A whole-line comment, and a trailing one the quote rule refuses.
      '; a comment',
      '; a = b',
      "x = 1 ; it's",
      // After `$`, PHP reads a quote as a plain character.
      "x = $' '",
      'x = $" "',
      "x = $\\' '",
      'x = ${a',
      'x = 1 ; $5',
      "x = 'a$'",
      // Inside double quotes, only `${NAME}`.
      'x = "${a"',
      'x = "${ab:-\\}"',
      'x = "${ab:-$}"',
      'x = "${a b}"',
      'x = "${}"',
    ]) {
      expect(directivesProblem(text), text).not.toBeNull();
    }
    expect(directivesProblem('memory_limit = 1G\n[PHP]')).toBe('Line 2: sections are not allowed.');
    expect(directivesProblem("x = $' '")).toBe(
      "Line 1: '$' is allowed only inside double quotes, and '${' only as ${NAME}.",
    );
    const line = 'k = v\n';
    const full = line.repeat(Math.floor(MAX_DIRECTIVES_BYTES / line.length));
    expect(directivesProblem(full)).toBeNull();
    expect(directivesProblem(`${full}x = 1\n`)).toMatch(/over the 8192-byte limit/);
    // Bytes, not characters: 'é' is two.
    expect(directivesProblem(`k = ${'é'.repeat(4095)}`)).toMatch(/over the 8192-byte limit/);
  });
});

describe('FPM checks', () => {
  test('the order holds under dynamic (also when pm is unset) and nowhere else', () => {
    const draft = fpmDraft({ fpm: { start_servers: 4 } });
    expect(fpmProblems(draft, FPM_DEFAULTS).start_servers).toBe(
      'Must be within the spare servers (1–3).',
    );
    expect(fpmProblems({ ...draft, pm: 'ondemand' }, FPM_DEFAULTS)).toEqual({});
    expect(fpmProblems({ ...draft, max_spare_servers: '8' }, FPM_DEFAULTS).max_spare_servers).toBe(
      'Must be at most the max children (5).',
    );
    expect(fpmProblems({ ...draft, max_spare_servers: '4' }, FPM_DEFAULTS)).toEqual({});
  });
});

describe('a save', () => {
  const stored: PhpSettings = {
    ini: { memory_limit_mb: 256, display_errors: false },
    fpm: { max_children: 10 },
    extensions: { enable: ['gmp'] },
    directives: 'opcache.jit = tracing',
  };

  test('each tab replaces only its own part of the line', () => {
    const ini = { ...phpIniDraft(stored), memory_limit_mb: '', date_timezone: ' Asia/Yangon ' };
    expect(withPhpIni(stored, ini)).toEqual({
      ini: { display_errors: false, date_timezone: 'Asia/Yangon' },
      fpm: { max_children: 10 },
      extensions: { enable: ['gmp'] },
      directives: 'opcache.jit = tracing',
    });
    const fpm = { ...fpmDraft(stored), max_children: '' };
    expect(withFpm(stored, fpm)).toEqual({
      ini: { memory_limit_mb: 256, display_errors: false },
      extensions: { enable: ['gmp'] },
      directives: 'opcache.jit = tracing',
    });
  });

  test('the extensions go as enable and disable against the defaults', () => {
    const extensions: PhpExtensionInfo[] = [
      { name: 'core', class: 'builtin', enabled: true },
      { name: 'intl', class: 'default', enabled: true },
      { name: 'curl', class: 'default', enabled: true },
      { name: 'xsl', class: 'optional', enabled: false },
      { name: 'gmp', class: 'optional', enabled: true },
    ];
    const switches = { core: true, intl: false, curl: true, xsl: true, gmp: true };
    expect(withExtensions({}, extensions, switches)).toEqual({
      extensions: { enable: ['gmp', 'xsl'], disable: ['intl'] },
    });
    expect(
      withExtensions({}, extensions, {
        core: true,
        intl: true,
        curl: true,
        xsl: false,
        gmp: false,
      }),
    ).toEqual({});
  });
});

import { describe, expect, test } from 'vitest';
import type { RewritePreset } from '../bridge';
import {
  chooseRewrite,
  defaultPhpLine,
  detectedChoice,
  editRewrite,
  folderProblemText,
  nodeChoices,
  parentSuggestion,
  phpChoices,
  resetRewrite,
  rewriteDiffers,
  rewriteDraft,
  rewriteLabel,
  rewriteRequest,
  runningDirChoices,
  slugFromFolder,
  slugProblem,
  toWebDir,
  webDirProblem,
} from './siteForm';

describe('slugFromFolder', () => {
  test('names the site after the folder, as the core accepts it', () => {
    expect(slugFromFolder('/home/you/code/myapp')).toBe('myapp');
    expect(slugFromFolder('/home/you/code/My App_2/')).toBe('my-app-2');
    expect(slugFromFolder('C:\\Users\\you\\code\\Shop.Front\\')).toBe('shop-front');
    expect(slugFromFolder('/code/--café--')).toBe('cafe');
  });

  test('skips a web root folder for the project above it', () => {
    expect(slugFromFolder('/code/customer-portal/public')).toBe('customer-portal');
    expect(slugFromFolder('/code/shop/web/')).toBe('shop');
  });

  test('keeps to 63 characters with no hyphen left at the cut', () => {
    const slug = slugFromFolder(`/code/${'a'.repeat(62)}-tail`);
    expect(slug).toBe('a'.repeat(62));
    expect(slugProblem(slug)).toBeNull();
  });

  test('gives nothing when no usable name is left', () => {
    expect(slugFromFolder('/')).toBe('');
    expect(slugFromFolder('/code/___')).toBe('');
    expect(slugFromFolder('/code/localhost')).toBe('');
  });
});

describe('slugProblem', () => {
  test('mirrors the core rule', () => {
    expect(slugProblem('myapp-2')).toBeNull();
    expect(slugProblem('')).not.toBeNull();
    expect(slugProblem('a'.repeat(64))).not.toBeNull();
    expect(slugProblem('MyApp')).not.toBeNull();
    expect(slugProblem('my_app')).not.toBeNull();
    expect(slugProblem('-myapp')).not.toBeNull();
    expect(slugProblem('myapp-')).not.toBeNull();
    expect(slugProblem('localhost')).not.toBeNull();
  });
});

describe('nodeChoices', () => {
  test('offers None and the installed majors, and keeps a stored one that is not installed', () => {
    expect(nodeChoices(['16', '22'], null)).toEqual([
      { value: '', label: 'None' },
      { value: '22', label: 'Node 22' },
      { value: '16', label: 'Node 16' },
    ]);
    expect(nodeChoices(['16', '22'], '18').map((choice) => choice.label)).toEqual([
      'None',
      'Node 22',
      'Node 18 (not installed)',
      'Node 16',
    ]);
  });
});

describe('phpChoices', () => {
  test('lists installed lines, then the catalog lines Add would install, newest first', () => {
    const choices = phpChoices(['8.4'], ['8.5', '8.4', '8.10']);
    expect(choices).toEqual([
      { line: '8.10', label: 'PHP 8.10 (will be installed)', installed: false },
      { line: '8.5', label: 'PHP 8.5 (will be installed)', installed: false },
      { line: '8.4', label: 'PHP 8.4', installed: true },
    ]);
    expect(defaultPhpLine(choices)).toBe('8.4');
  });

  test('defaults to the newest offered line when none is installed', () => {
    expect(defaultPhpLine(phpChoices([], ['8.4', '8.5']))).toBe('8.5');
    expect(defaultPhpLine(phpChoices([], []))).toBe('');
  });
});

describe('the running directory', () => {
  test('preselects what detect suggests, and nothing without a detect', () => {
    expect(
      detectedChoice({
        subfolders: ['app', 'public'],
        web_dir: 'public',
        rewrite: 'front_controller',
      }),
    ).toEqual({ webDir: 'public', rewrite: 'front_controller' });
    expect(detectedChoice(null)).toEqual({ webDir: '', rewrite: 'clean_urls' });
  });

  test('offers the folder itself, its subfolders and always the current choice', () => {
    expect(runningDirChoices(['app', 'public'], 'public').map((choice) => choice.value)).toEqual([
      '',
      'app',
      'public',
    ]);
    expect(runningDirChoices([], 'web/public').map((choice) => choice.value)).toEqual([
      '',
      'web/public',
    ]);
  });

  test('stores a typed path without its outer slashes and refuses what the core refuses', () => {
    expect(toWebDir(' /public/app/ ')).toBe('public/app');
    expect(toWebDir('/')).toBe('');
    expect(webDirProblem(toWebDir('/public/app/'))).toBeNull();
    for (const typed of [
      '..',
      'public/../x',
      './x',
      'a\\b',
      'a//b',
      '//',
      '//public',
      'a$b',
      'a\u0007b',
    ]) {
      expect(webDirProblem(toWebDir(typed)), typed).not.toBeNull();
    }
  });

  test('suggests the parent folder only for a site directory named like a web root', () => {
    expect(parentSuggestion('/code/shop/public', '')).toEqual({
      root: '/code/shop',
      webDir: 'public',
    });
    expect(parentSuggestion('/code/shop/webroot/', '')).toEqual({
      root: '/code/shop',
      webDir: 'webroot',
    });
    expect(parentSuggestion('C:\\code\\shop\\www', '')).toEqual({
      root: 'C:\\code\\shop',
      webDir: 'www',
    });
    expect(parentSuggestion('/code/shop/public', 'dist')).toBeNull();
    expect(parentSuggestion('/code/shop', '')).toBeNull();
    expect(parentSuggestion('/public', '')).toBeNull();
  });
});

describe('the URL rewrite draft', () => {
  const presets: RewritePreset[] = [
    { id: 'clean_urls', label: 'Clean URLs', rules: 'clean' },
    { id: 'front_controller', label: 'Front controller', rules: 'front' },
    { id: 'none', label: 'None', rules: '' },
  ];
  const stored = { preset: 'clean_urls', rules: 'clean' } as const;

  test('a preset fills the text, and Save sends it without rules', () => {
    const draft = chooseRewrite(rewriteDraft(stored), 'front_controller', presets, stored);
    expect(draft).toMatchObject({ preset: 'front_controller', rules: 'front' });
    expect(rewriteDiffers(draft, stored)).toBe(true);
    expect(rewriteRequest(draft)).toEqual({ preset: 'front_controller', rules: null });
  });

  test('an edit switches to Custom, which Save sends and Reset undoes', () => {
    const chosen = chooseRewrite(rewriteDraft(stored), 'front_controller', presets, stored);
    const edited = editRewrite(chosen, 'mine');
    expect(edited).toMatchObject({ preset: 'custom', rules: 'mine' });
    expect(rewriteRequest(edited)).toEqual({ preset: 'custom', rules: 'mine' });
    expect(resetRewrite(edited)).toMatchObject({ preset: 'front_controller', rules: 'front' });
    expect(chooseRewrite(chosen, 'custom', presets, stored)).toMatchObject({
      preset: 'custom',
      rules: 'front',
    });
  });

  test('Reset on stored custom rules brings them back', () => {
    const custom = { preset: 'custom', rules: 'kept' } as const;
    const edited = editRewrite(rewriteDraft(custom), 'changed');
    expect(rewriteDiffers(edited, custom)).toBe(true);
    expect(rewriteDiffers(resetRewrite(edited), custom)).toBe(false);
  });

  test('Custom brings the stored rules back after a preset, and Reset keeps them', () => {
    const custom = { preset: 'custom', rules: 'kept' } as const;
    const preset = chooseRewrite(rewriteDraft(custom), 'none', presets, custom);
    const back = chooseRewrite(preset, 'custom', presets, custom);
    expect(back).toMatchObject(custom);
    expect(resetRewrite(editRewrite(back, 'changed'))).toMatchObject(custom);
  });

  test('names each preset, and Custom', () => {
    expect(rewriteLabel('none', presets)).toBe('None');
    expect(rewriteLabel('custom', presets)).toBe('Custom');
    expect(rewriteLabel('none', [])).toBe('');
  });
});

describe('folderProblemText', () => {
  test('names each folder rule, and reads a missing reason as a missing folder', () => {
    expect(folderProblemText({ folder_missing: false, folder_reason: null })).toBeNull();
    expect(folderProblemText({ folder_missing: true })?.label).toBe('Folder missing');
    expect(folderProblemText({ folder_missing: true, folder_reason: null })?.label).toBe(
      'Folder missing',
    );
    expect(folderProblemText({ folder_missing: true, folder_reason: 'links_outside' })?.label).toBe(
      'Folder links outside itself',
    );
    expect(folderProblemText({ folder_missing: true, folder_reason: 'inside_data' })?.label).toBe(
      "Folder is inside CK Dev's data",
    );
    expect(folderProblemText({ folder_missing: true, folder_reason: 'dollar' })?.label).toBe(
      'Folder path has a $',
    );
  });
});

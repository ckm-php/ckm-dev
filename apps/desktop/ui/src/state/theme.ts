import type { Bridge, Theme } from '../bridge';

/**
 * Shows `theme` now. Light and dark set `data-theme` on the root; System removes it, so the
 * stylesheet follows the OS setting (`tokens.css`). Only an attribute changes, never an inline
 * style, so the CSP holds.
 */
export function applyTheme(theme: Theme, root: HTMLElement = document.documentElement): void {
  if (theme === 'system') {
    delete root.dataset.theme;
  } else {
    root.dataset.theme = theme;
  }
}

/** The stored theme; System when the settings cannot be read, so the window still opens. */
export async function loadTheme(bridge: Bridge): Promise<Theme> {
  try {
    return (await bridge.settings()).settings.theme;
  } catch (reason: unknown) {
    console.error('settings could not be read for the theme', reason);
    return 'system';
  }
}

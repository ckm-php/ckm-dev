import type { Bridge, Theme } from '../bridge';

/** System removes `data-theme`; only an attribute changes, so the CSP holds. */
export function applyTheme(theme: Theme, root: HTMLElement = document.documentElement): void {
  if (theme === 'system') {
    delete root.dataset.theme;
  } else {
    root.dataset.theme = theme;
  }
}

/** System if unreadable. */
export async function loadTheme(bridge: Bridge): Promise<Theme> {
  try {
    return (await bridge.settings()).settings.theme;
  } catch (reason: unknown) {
    console.error('settings could not be read for the theme', reason);
    return 'system';
  }
}

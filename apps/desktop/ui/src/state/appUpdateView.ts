import type { AppUpdate } from '../bridge';

/** What About's update card shows for the app's own update, read from its phase alone. */
export interface AppUpdateView {
  title: string;
  /** One plain line under the title. */
  detail: string | null;
  /** The signed release notes, shown before Update. */
  notes: string | null;
  /** Why it stopped, shown in full. */
  error: string | null;
  /** A step is running: a progress bar and no buttons. */
  working: boolean;
  /** The install button's label; null when the window cannot install it now. */
  install: string | null;
  /** Offer the release page, the way out whenever the window cannot install. */
  releasePage: boolean;
}

/** The engine restarts once after the update, so the user is told before Update. */
export const SERVICES_PAUSE = 'Your services pause for a few seconds while the engine restarts.';

/** A package size for one line: `11.5 MB`, `840 kB`. */
export function sizeText(bytes: number): string {
  if (bytes < 1_000_000) return `${Math.max(1, Math.round(bytes / 1000))} kB`;
  return `${(bytes / 1_000_000).toFixed(1)} MB`;
}

const UP_TO_DATE: AppUpdateView = {
  title: 'CK Dev is up to date',
  detail: null,
  notes: null,
  error: null,
  working: false,
  install: null,
  releasePage: false,
};

/** The card for `update` (null: up to date). */
export function appUpdateView(update: AppUpdate | null): AppUpdateView {
  if (update === null) return UP_TO_DATE;
  const name = `CK Dev ${update.version}`;
  const size = sizeText(update.size);
  switch (update.phase) {
    case 'available':
      return update.can_install
        ? {
            ...UP_TO_DATE,
            title: `${name} is available`,
            detail: `${size} download and one password prompt; CK Dev then reopens on the new version. ${SERVICES_PAUSE}`,
            notes: update.notes,
            install: 'Update',
          }
        : {
            ...UP_TO_DATE,
            title: `${name} is available`,
            detail: `${size}. This copy of CK Dev cannot install it itself; download it from the release page.`,
            notes: update.notes,
            releasePage: true,
          };
    case 'downloading':
      return {
        ...UP_TO_DATE,
        title: `Downloading ${name}…`,
        detail: `${size}, checked against the signed catalog.`,
        working: true,
      };
    case 'password':
      return {
        ...UP_TO_DATE,
        title: 'Waiting for your password',
        detail: `Type your system password in the prompt to install ${name}.`,
        working: true,
      };
    case 'installing':
      return {
        ...UP_TO_DATE,
        title: `Installing ${name}…`,
        detail: `CK Dev then reopens on the new version. ${SERVICES_PAUSE}`,
        working: true,
      };
    case 'installed':
      return update.error === null
        ? {
            ...UP_TO_DATE,
            title: `${name} is installed`,
            detail: 'CK Dev is reopening on the new version.',
            working: true,
          }
        : {
            ...UP_TO_DATE,
            title: `${name} is installed`,
            detail: 'Open CK Dev again from the menu to start the new version.',
            error: update.error,
          };
    case 'failed':
      return {
        ...UP_TO_DATE,
        title: `${name} was not installed`,
        detail: update.can_install
          ? `Try again, or download it from the release page. ${SERVICES_PAUSE}`
          : 'Download it from the release page.',
        notes: update.notes,
        error: update.error,
        install: update.can_install ? 'Try again' : null,
        releasePage: true,
      };
  }
}

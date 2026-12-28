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

/**
 * The app version as shown: `1.0.1` reads `1.00.001`. Anything but a plain `X.Y.Z` is unchanged.
 */
export function displayVersion(version: string): string {
  const parts = version.split('.');
  if (parts.length !== 3 || !parts.every((part) => /^\d+$/.test(part))) return version;
  const [major = '', minor = '', patch = ''] = parts;
  return `${major}.${minor.padStart(2, '0')}.${patch.padStart(3, '0')}`;
}

/** The catalog checks of this window run, for the card while there is no offer. */
export interface AppCheck {
  /** The running version; null until the app info arrives. */
  version: string | null;
  /** When the last check succeeded (ms since the epoch); null before one did. */
  checkedAt: number | null;
  /** Why the last check failed; null when it did not. */
  error: string | null;
}

/** Local `HH:MM`. */
function clockText(time: number): string {
  const date = new Date(time);
  const two = (value: number) => String(value).padStart(2, '0');
  return `${two(date.getHours())}:${two(date.getMinutes())}`;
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

function noOfferView({ version, checkedAt, error }: AppCheck): AppUpdateView {
  if (error !== null) {
    return {
      ...UP_TO_DATE,
      title: 'Could not check for updates',
      detail: checkedAt === null ? null : `Last checked ${clockText(checkedAt)}`,
      error,
    };
  }
  if (checkedAt === null) return { ...UP_TO_DATE, title: 'Checking for updates…' };
  const name = version === null ? 'CK Dev' : `CK Dev ${displayVersion(version)}`;
  return {
    ...UP_TO_DATE,
    title: `${name} is the latest version · checked ${clockText(checkedAt)}`,
  };
}

/** The card for `update`; null is no offer, described by `check` when the caller has it. */
export function appUpdateView(update: AppUpdate | null, check?: AppCheck): AppUpdateView {
  if (update === null) return check ? noOfferView(check) : UP_TO_DATE;
  const name = `CK Dev ${displayVersion(update.version)}`;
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

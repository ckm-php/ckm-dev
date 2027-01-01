import type { AppUpdate } from '../bridge';

/** What About's update card shows for the app's own update, read from its phase alone. */
export interface AppUpdateView {
  title: string;
  detail: string | null;
  /** Shown before Update. */
  notes: string | null;
  error: string | null;
  /** Progress bar, no buttons. */
  working: boolean;
  /** Null when the window cannot install now. */
  install: string | null;
  /** The way out when the window cannot install. */
  releasePage: boolean;
}

/** The engine restarts once after the update. */
export const SERVICES_PAUSE = 'Your services pause for a few seconds while the engine restarts.';

/** A package size for one line: `11.5 MB`, `840 kB`. */
export function sizeText(bytes: number): string {
  if (bytes < 1_000_000) return `${Math.max(1, Math.round(bytes / 1000))} kB`;
  return `${(bytes / 1_000_000).toFixed(1)} MB`;
}

/** The catalog checks of this window run, for the card while there is no offer. */
export interface AppCheck {
  version: string | null;
  /** Milliseconds since the epoch. */
  checkedAt: number | null;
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
  const name = version === null ? 'CK Dev' : `CK Dev ${version}`;
  return {
    ...UP_TO_DATE,
    title: `${name} is the latest version · checked ${clockText(checkedAt)}`,
  };
}

/** `check` describes the no-offer case. */
export function appUpdateView(update: AppUpdate | null, check?: AppCheck): AppUpdateView {
  if (update === null) return check ? noOfferView(check) : UP_TO_DATE;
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
    case 'unconfirmed':
      return {
        ...UP_TO_DATE,
        title: `${name} is not confirmed yet`,
        detail: update.error,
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

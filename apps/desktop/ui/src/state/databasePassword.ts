import type { Bridge, PasswordStatus } from '../bridge';
import type { StatusState } from './useStatus';

/** The databases whose login on 127.0.0.1 can ask for a password. */
export type PasswordDatabase = 'postgresql' | 'mysql';

/** The bridge's calls for one database's password. */
export function passwordCalls(bridge: Bridge, database: PasswordDatabase) {
  return database === 'mysql'
    ? {
        status: () => bridge.mysqlPasswordStatus(),
        set: (password: string) => bridge.mysqlPasswordSet(password),
        clear: () => bridge.mysqlPasswordClear(),
      }
    : {
        status: () => bridge.postgresqlPasswordStatus(),
        set: (password: string) => bridge.postgresqlPasswordSet(password),
        clear: () => bridge.postgresqlPasswordClear(),
      };
}

interface PasswordCopy {
  name: string;
  /** What 127.0.0.1 asks for now. */
  asks: string;
  asksNothing: string;
  /** Shown under the sentence, one paragraph each. */
  notes: readonly string[];
  setMessage: string;
  removeMessage: string;
}

export const PASSWORD_COPY: Readonly<Record<PasswordDatabase, PasswordCopy>> = {
  postgresql: {
    name: 'PostgreSQL',
    asks: 'Connections on 127.0.0.1 ask for your password.',
    asksNothing: 'Connections on 127.0.0.1 ask for no password.',
    notes: [],
    setMessage:
      'Roles without a password stop working over TCP (127.0.0.1). CK Dev and the terminal commands still connect through the private socket.',
    removeMessage:
      'Programs on this computer can then sign in as postgres on 127.0.0.1 without one. The private socket stays open to your user only.',
  },
  mysql: {
    name: 'MySQL',
    asks: 'root on 127.0.0.1:13306 asks for your password.',
    asksNothing: 'root on 127.0.0.1:13306 asks for no password.',
    notes: [
      'The password protects only that login. The terminal mysql command and Stop all keep working without it. phpMyAdmin on localhost:8900 still opens as root without a password.',
      'A client with encryption turned off may need --get-server-public-key the first time (error 2061).',
    ],
    setMessage:
      'Programs that sign in as root on 127.0.0.1:13306 then need it. The terminal mysql command, phpMyAdmin and Stop all keep working without it.',
    removeMessage:
      'Programs on this computer can then sign in as root on 127.0.0.1:13306 without one.',
  },
};

interface PasswordChange {
  run: StatusState['run'];
  action: () => Promise<PasswordStatus>;
  /** Reads the choice again after a failure. */
  read: () => Promise<PasswordStatus>;
  onChange: (status: PasswordStatus) => void;
  onDone: () => void;
  onError: (reason: unknown) => void;
}

/** Runs a set or a removal, then hands on the choice that holds now, also when it failed. */
export function changePassword({
  run,
  action,
  read,
  onChange,
  onDone,
  onError,
}: PasswordChange): Promise<void> {
  return run(async () => {
    onChange(await action());
    onDone();
  }).catch((reason: unknown) => {
    onError(reason);
    // A change can fail after the password is in place, so the tab shows what holds now.
    return read().then(onChange, () => undefined);
  });
}

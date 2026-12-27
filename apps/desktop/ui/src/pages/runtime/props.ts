import type { Bridge } from '../../bridge';
import type { CatalogState } from '../../state/useCatalog';
import type { RuntimeActions } from '../../state/useRuntimeActions';
import type { StatusState } from '../../state/useStatus';

/** What every page that shows runtimes gets from App: one catalog, one poller, one action runner. */
export interface RuntimePageProps {
  bridge: Bridge;
  /** The shared catalog listing (D10): cached rows first, then the start's refresh. */
  catalog: CatalogState;
  /** The one status poller: service states, and `run` for service actions. */
  statusState: StatusState;
  /** Install, Update, Uninstall and the open actions, with their progress and error. */
  actions: RuntimeActions;
}

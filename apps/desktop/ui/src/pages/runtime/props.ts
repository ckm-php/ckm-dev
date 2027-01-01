import type { Bridge } from '../../bridge';
import type { CatalogState } from '../../state/useCatalog';
import type { RuntimeActions } from '../../state/useRuntimeActions';
import type { StatusState } from '../../state/useStatus';

/** What every page that shows runtimes gets from App: one catalog, one poller, one action runner. */
export interface RuntimePageProps {
  bridge: Bridge;
  catalog: CatalogState;
  statusState: StatusState;
  actions: RuntimeActions;
}

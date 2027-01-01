import { Button, Progress } from '../../components';
import { CircleArrowUp, Download } from '../../components/icons';
import { formatElapsed } from '../../operation';
import type { RuntimeSlot } from '../../state/runtimeGroups';
import type { RuntimeActions } from '../../state/useRuntimeActions';
import { updateLabel } from '../../state/versionText';

interface SlotActionsProps {
  slot: RuntimeSlot;
  actions: RuntimeActions;
  /** Something else runs. */
  disabled?: boolean;
  /** Where the view already has a main button. */
  variant?: 'primary' | 'secondary';
}

/** Install or Update, or this slot's running progress; nothing when current. */
export function SlotActions({
  slot,
  actions,
  disabled = false,
  variant = 'primary',
}: SlotActionsProps) {
  const { active } = actions;
  if (active?.slot === slot.slot) {
    return (
      <div className="row-busy" role="status">
        <Progress label={active.label} />
        <span>
          {active.label} {formatElapsed((actions.now - active.startedAt) / 1000)}
        </span>
      </div>
    );
  }
  const action = slot.action;
  if (action?.kind === 'install') {
    return (
      <Button
        size="sm"
        variant={variant}
        icon={Download}
        disabled={disabled || actions.busy}
        onClick={() => actions.install(slot, action.version)}
      >
        Install
      </Button>
    );
  }
  if (action?.kind === 'update') {
    return (
      <Button
        size="sm"
        variant={variant}
        icon={CircleArrowUp}
        disabled={disabled || actions.busy}
        onClick={() => actions.requestUpdate(slot, action.update)}
      >
        {updateLabel(action.update)}
      </Button>
    );
  }
  return null;
}

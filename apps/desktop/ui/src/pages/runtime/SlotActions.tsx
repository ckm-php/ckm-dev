import { Button, Progress } from '../../components';
import { CircleArrowUp, Download } from '../../components/icons';
import { formatElapsed } from '../../operation';
import type { RuntimeSlot } from '../../state/runtimeGroups';
import type { RuntimeActions } from '../../state/useRuntimeActions';
import { updateLabel } from '../../state/versionText';

interface SlotActionsProps {
  slot: RuntimeSlot;
  actions: RuntimeActions;
  /** Something else runs (a catalog refresh, a service action), so the buttons wait. */
  disabled?: boolean;
  /** Secondary where the view already has its main button (a card header, a second list). */
  variant?: 'primary' | 'secondary';
}

/**
 * A slot's Install or Update button, or the running action's progress and elapsed time when it
 * is this slot's; nothing when the slot is current. Every page with runtime rows uses it.
 */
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

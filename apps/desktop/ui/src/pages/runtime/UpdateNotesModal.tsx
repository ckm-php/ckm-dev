import { Button, Modal } from '../../components';
import { CircleArrowUp } from '../../components/icons';
import type { PendingUpdate } from '../../state/useRuntimeActions';
import {
  NO_CHANGE_NOTES,
  changeHeading,
  changesWithNotes,
  updateLabel,
  versionText,
} from '../../state/versionText';

interface UpdateNotesModalProps {
  pending: PendingUpdate | null;
  onCancel: () => void;
  onConfirm: () => void;
}

/** The catalog's change notes for an update, shown before it runs; App renders it once. */
export function UpdateNotesModal({ pending, onCancel, onConfirm }: UpdateNotesModalProps) {
  const notes = pending ? changesWithNotes(pending.update.changes) : [];
  return (
    <Modal
      open={pending !== null}
      title={pending ? `${updateLabel(pending.update)}?` : ''}
      subtitle={
        pending
          ? `${pending.slot.product} ${versionText(pending.update.installed)} is replaced${
              pending.update.kind === 'rebuild' ? ' by a new build of it' : ''
            }. ${
              pending.slot.newest.tool
                ? 'Your services keep running.'
                : 'Your services stop briefly and come back.'
            }`
          : undefined
      }
      onClose={onCancel}
      footer={
        <>
          <Button onClick={onCancel}>Cancel</Button>
          <Button variant="primary" icon={CircleArrowUp} onClick={onConfirm}>
            Update
          </Button>
        </>
      }
    >
      {notes.length === 0 ? (
        <p className="muted">{NO_CHANGE_NOTES}</p>
      ) : (
        notes.map((change) => (
          <section key={change.version} aria-label={changeHeading(change)}>
            <h3 className="runtime-section-title">{changeHeading(change)}</h3>
            <p className="runtime-notes-text">{change.notes}</p>
          </section>
        ))
      )}
    </Modal>
  );
}

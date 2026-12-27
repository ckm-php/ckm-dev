import { Button } from './Button';
import { Copy } from './icons';
import { useToast } from './Toast';

export interface CopyLinesProps {
  lines: readonly string[];
  /** What the lines are for, above them (for example "For your app’s .env"). */
  caption: string;
  /** The read-only block's accessible name. */
  label: string;
  /** The toast after a copy. */
  copied: string;
}

/** Read-only lines, such as an app's `.env` lines, with one Copy for all of them. */
export function CopyLines({ lines, caption, label, copied }: CopyLinesProps) {
  const toast = useToast();
  const text = lines.join('\n');
  const copy = async () => {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(`${text}\n`);
      toast.show({ kind: 'success', text: copied });
    } catch {
      toast.show({
        kind: 'warning',
        text: 'Could not copy. Select the lines and copy them instead.',
      });
    }
  };
  return (
    <div className="copy-lines">
      <div className="config-toolbar">
        <span className="config-picker">{caption}</span>
        <Button size="sm" icon={Copy} onClick={() => void copy()}>
          Copy
        </Button>
      </div>
      <pre className="config-text" tabIndex={0} aria-label={label}>
        {text}
      </pre>
    </div>
  );
}

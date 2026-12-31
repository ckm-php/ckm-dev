import { useState } from 'react';
import type { Bridge, SiteInfo } from '../bridge';
import { nothingChanged } from '../bridge/errors';
import { Banner, Button, Card, useConfirm } from '../components';
import { mapError } from '../state/errorMap';
import type { StatusState } from '../state/useStatus';
import { ServiceControls, ServiceFacts, ServiceLog } from './RuntimeDialog';

/** The core's limits for a start-up command. */
const MAX_SCRIPT_BYTES = 4096;
const MIN_PORT = 1024;
const MAX_PORT = 65535;

interface StartupTabProps {
  bridge: Bridge;
  site: SiteInfo;
  statusState: StatusState;
  /** The page is busy with a change. */
  busy: boolean;
  /** Runs one action with the whole page busy; the text it returns is toasted. */
  onRun: (action: () => Promise<string | null>) => Promise<void>;
  onServicesChanged: () => void;
}

/**
 * The site's start-up command: the script CK Dev runs beside the services, then its state,
 * controls and log. A save restarts the engine and starts the command.
 */
export function StartupTab({
  bridge,
  site,
  statusState,
  busy,
  onRun,
  onServicesChanged,
}: StartupTabProps) {
  const confirm = useConfirm();
  const startup = site.startup;
  const [script, setScript] = useState(startup?.script ?? '');
  const [port, setPort] = useState(startup?.port?.toString() ?? '');
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<{ title: string; text: string } | null>(null);

  const bytes = new TextEncoder().encode(script).length;
  const portNumber = port.trim() === '' ? null : Number(port);
  const portValid =
    portNumber === null ||
    (Number.isInteger(portNumber) && portNumber >= MIN_PORT && portNumber <= MAX_PORT);
  const changed = script !== (startup?.script ?? '') || portNumber !== (startup?.port ?? null);
  const valid = script.trim() !== '' && bytes <= MAX_SCRIPT_BYTES && portValid;

  const apply = (next: string | null, nextPort: number | null) =>
    void onRun(async () => {
      setSaving(true);
      setProblem(null);
      try {
        const saved = await bridge.siteSetStartup(site.slug, next, nextPort);
        const command = saved.site.startup;
        setScript(command?.script ?? '');
        setPort(command?.port?.toString() ?? '');
        const failures = saved.apply.failed.map((item) => `${item.service}: ${item.reason}`);
        if (saved.start_error !== null) failures.unshift(saved.start_error.message);
        if (failures.length > 0) {
          setProblem({
            title:
              saved.start_error !== null
                ? 'Saved, but the command did not start'
                : 'Saved, but the engine did not fully come back',
            text: failures.join('\n'),
          });
          return null;
        }
        return command ? 'Saved; the command is running.' : 'The start-up command is removed.';
      } catch (reason: unknown) {
        if (!nothingChanged(reason)) throw reason;
        setProblem({ title: 'Nothing was changed', text: mapError(reason).details });
        return null;
      } finally {
        setSaving(false);
        onServicesChanged();
      }
    });

  const remove = async () => {
    const ok = await confirm({
      title: 'Remove the start-up command?',
      message: `CK Dev stops it and forgets the script of ${site.domain}.`,
      confirmLabel: 'Remove',
      destructive: true,
    });
    if (ok) apply(null, null);
  };

  const service = statusState.status?.services.find((item) => item.id === startup?.service) ?? null;
  const lastError =
    service?.state === 'stopped' || service?.state === 'failed' ? service.last_error : null;

  return (
    <>
      {problem !== null && (
        <Banner kind="danger" title={problem.title} onDismiss={() => setProblem(null)}>
          <div className="error-details">
            <p className="mono">{problem.text}</p>
          </div>
        </Banner>
      )}
      <Card title="Start-up command" aria-label="Start-up command">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            if (changed && valid && !busy) apply(script, portNumber);
          }}
        >
          <div className="form-grid">
            <label className="field field-wide">
              Script
              <textarea
                className="input settings-directives"
                rows={8}
                value={script}
                disabled={busy}
                aria-invalid={bytes > MAX_SCRIPT_BYTES || undefined}
                onChange={(event) => setScript(event.target.value)}
                autoComplete="off"
                spellCheck={false}
              />
              <span className="field-hint">
                {bytes} of {MAX_SCRIPT_BYTES} bytes. It runs with /bin/sh in the site folder, as
                you, with SITE_NAME, SITE_DOMAIN, SITE_DIR and SITE_URL set.
              </span>
            </label>
            <label className="field">
              Port (optional)
              <input
                className="input"
                inputMode="numeric"
                value={port}
                disabled={busy}
                aria-invalid={!portValid || undefined}
                onChange={(event) => setPort(event.target.value)}
                autoComplete="off"
              />
              <span className={portValid ? 'field-hint' : 'field-error'}>
                {portValid
                  ? 'CK Dev waits for this port before the command counts as running.'
                  : `A number from ${MIN_PORT} to ${MAX_PORT}.`}
              </span>
            </label>
          </div>
          <div className="form-actions">
            <Button
              type="submit"
              variant="primary"
              loading={saving}
              disabled={!changed || !valid || busy}
            >
              Save
            </Button>
            {startup && (
              <Button disabled={busy} onClick={() => void remove()}>
                Remove
              </Button>
            )}
          </div>
          <p className="form-note">
            CK Dev cannot keep your command on 127.0.0.1. End the script with{' '}
            <span className="mono">exec &lt;program&gt;</span> so Stop ends it cleanly. Save
            restarts the services for a few seconds.
          </p>
        </form>
      </Card>
      {startup && (
        <Card title="Command" aria-label="Command">
          <div className="topic-body">
            {lastError && (
              <Banner kind="danger" title="The command is not running">
                <p className="mono">{lastError}</p>
              </Banner>
            )}
            <ServiceFacts slot={{ slot: startup.service }} status={statusState.status} />
            <ServiceControls
              bridge={bridge}
              slot={{ slot: startup.service, title: 'Start-up command' }}
              status={statusState.status}
              run={statusState.run}
              busy={busy || statusState.busy}
              stopMessage="Whatever the command serves stops answering until it starts again."
            />
            <ServiceLog key={startup.service} bridge={bridge} id={`service:${startup.service}`} />
          </div>
        </Card>
      )}
    </>
  );
}

import { Button, Card, CopyLines, EmptyState, PageHeader } from '../components';
import { ExternalLink, Inbox } from '../components/icons';
import { connectionLines, runtimeSlots } from '../state/runtimeGroups';
import { versionText } from '../state/versionText';
import { AboutTab, ServiceControls, ServiceFacts, ServiceLog } from './RuntimeDialog';
import { SlotActions } from './runtime/SlotActions';
import type { RuntimePageProps } from './runtime/props';
import '../styles/topic.css';

/** Mailpit's SMTP address: PHP's mail() and an app's SMTP settings both send here (D38). */
const SMTP_ADDRESS = '127.0.0.1:11025';

/**
 * Mailpit: its state and controls with Open inbox, where mail goes, the lines an app's `.env`
 * needs, its log, then its version and Uninstall. The inbox opens in the browser; the window's
 * CSP keeps it out of the page.
 */
export function MailPage({ bridge, catalog, statusState, actions }: RuntimePageProps) {
  const { listing } = catalog;
  const mailpit =
    runtimeSlots(listing?.runtimes ?? [], listing?.updates ?? []).find(
      (slot) => slot.slot === 'mailpit',
    ) ?? null;
  const busy = statusState.busy || actions.busy;
  const running =
    statusState.status?.services.some(
      (service) => service.id === 'mailpit' && service.state === 'running',
    ) ?? false;

  return (
    <>
      <PageHeader title="Mail" subtitle="Catches every mail your sites send, so none goes out." />
      {listing !== null && !mailpit?.current && (
        <EmptyState
          icon={Inbox}
          title={mailpit ? 'Mailpit is not installed' : 'Nothing to show yet'}
          hint={
            mailpit
              ? 'Install it, and the mail your sites send lands in its inbox instead of going out.'
              : 'Refresh the catalog on the Runtimes page to see Mailpit for this computer.'
          }
          action={mailpit && <SlotActions slot={mailpit} actions={actions} />}
        />
      )}
      {mailpit?.current && (
        <>
          <Card
            title={mailpit.title}
            description={`Version ${versionText(mailpit.current.version)}`}
            actions={<SlotActions slot={mailpit} actions={actions} variant="secondary" />}
            aria-label={mailpit.title}
          >
            <div className="topic-body">
              <ServiceFacts slot={mailpit} status={statusState.status} />
              <ServiceControls
                bridge={bridge}
                slot={mailpit}
                status={statusState.status}
                run={statusState.run}
                busy={busy}
                extra={
                  // Open inbox starts Mailpit when stopped; Start stays the main button until then.
                  <Button
                    variant={running ? 'primary' : 'secondary'}
                    icon={ExternalLink}
                    disabled={busy}
                    onClick={actions.openMailInbox}
                  >
                    Open inbox
                  </Button>
                }
              />
              <p className="topic-note">
                PHP’s <span className="mono">mail()</span> lands here, and so does any app that
                sends over SMTP to <span className="mono">{SMTP_ADDRESS}</span>.
              </p>
              <CopyLines
                lines={connectionLines('mailpit')}
                caption="For your app’s .env"
                label="Mail connection lines, read-only"
                copied="Copied the connection lines."
              />
            </div>
          </Card>
          <Card title="Log" aria-label="Mailpit log">
            <ServiceLog bridge={bridge} id={`service:${mailpit.slot}`} />
          </Card>
          <Card title="About" aria-label="About Mailpit">
            <AboutTab
              bridge={bridge}
              slot={mailpit}
              run={statusState.run}
              busy={busy}
              onUninstall={(row) => void actions.uninstall(mailpit, row)}
            />
          </Card>
        </>
      )}
    </>
  );
}

import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, SiteInfo, TrustInfo } from '../bridge';
import {
  Button,
  Card,
  EmptyState,
  ErrorBanner,
  ListRow,
  PageHeader,
  StatusPill,
  useConfirm,
  useToast,
} from '../components';
import {
  ChevronLeft,
  Code,
  Copy,
  ExternalLink,
  FolderOpen,
  Globe,
  Lock,
  Terminal,
  Trash,
} from '../components/icons';
import { pageHref } from '../nav';
import { certificateExpiryText } from '../operation';
import { mapError, type MappedError } from '../state/errorMap';
import { phpLineOf } from '../state/siteForm';
import { RepairCard } from './RepairCard';

interface SiteDetailsPageProps {
  bridge: Bridge;
  slug: string;
  /** Called after a change that restarts services, so the sidebar can catch up. */
  onServicesChanged: () => void;
}

/** One site: its address, folder, PHP line and HTTPS, its actions, and the Repair syncs. */
export function SiteDetailsPage({ bridge, slug, onServicesChanged }: SiteDetailsPageProps) {
  const toast = useToast();
  const confirm = useConfirm();
  const [site, setSite] = useState<SiteInfo | null | undefined>(undefined);
  const [lines, setLines] = useState<string[]>([]);
  const [trust, setTrust] = useState<TrustInfo | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    // The trust read can take seconds (it runs certutil on every browser
    // store), so it loads on its own and never holds up the page.
    void bridge.trustStatus().then(
      (trustInfo) => {
        if (requestRef.current === request) setTrust(trustInfo);
      },
      (reason: unknown) => {
        if (requestRef.current === request) setError(mapError(reason));
      },
    );
    return Promise.all([bridge.sites(), bridge.installed()]).then(
      ([sites, installed]) => {
        if (requestRef.current !== request) return;
        setSite(sites.find((entry) => entry.slug === slug) ?? null);
        setLines(
          [
            ...new Set(
              installed.filter((row) => row.name === 'php').map((row) => phpLineOf(row.version)),
            ),
          ].sort(),
        );
      },
      (reason: unknown) => {
        if (requestRef.current === request) setError(mapError(reason));
      },
    );
  }, [bridge, slug]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const run = async (action: () => Promise<string | null>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(null);
    try {
      const text = await action();
      if (text) toast.show({ kind: 'success', text });
    } catch (reason: unknown) {
      setError(mapError(reason));
    } finally {
      await refresh();
      busyRef.current = false;
      setBusy(false);
    }
  };

  if (site === undefined) {
    return <BackLink />;
  }
  if (site === null) {
    return (
      <>
        <BackLink />
        <EmptyState
          icon={Globe}
          title="This site is not in your list"
          hint={`No site is named ${slug}. It may have been removed.`}
          action={
            <a className="btn btn-secondary btn-md" href={pageHref('sites')}>
              Show all sites
            </a>
          }
        />
      </>
    );
  }

  const copyUrl = async () => {
    try {
      if (!navigator.clipboard) throw new Error('no clipboard');
      await navigator.clipboard.writeText(site.url);
      toast.show({ kind: 'success', text: `Copied ${site.url}` });
    } catch {
      toast.show({ kind: 'warning', text: `Could not copy. The address is ${site.url}` });
    }
  };

  // A new line serves only after a restart, so the change restarts and brings the services back,
  // starting the new line's PHP when anything was running.
  const changeLine = (next: string) =>
    void run(async () => {
      await bridge.siteLine(site.slug, next);
      const applied = await bridge.applyRestart();
      if (applied.restarted.length > 0) await bridge.startAll();
      onServicesChanged();
      return `${site.domain} now runs PHP ${next}.`;
    });

  const remove = async () => {
    const ok = await confirm({
      title: `Remove ${site.domain}?`,
      message: `CK Dev stops serving it. The folder ${site.root} and its files are kept.`,
      confirmLabel: 'Remove site',
      destructive: true,
    });
    if (!ok) return;
    await run(async () => {
      await bridge.siteRemove(site.slug);
      window.location.hash = pageHref('sites');
      return `${site.domain} removed.`;
    });
  };

  const hasCertificate = site.certificate_expires !== null;
  const trusted = trust?.status === 'current';
  const https = !hasCertificate
    ? {
        status: 'stopped' as const,
        label: 'Not yet',
        text: 'The certificate is made at the next start.',
      }
    : trusted
      ? {
          status: 'running' as const,
          label: 'Trusted',
          text: capitalized(certificateExpiryText(site.certificate_expires)),
        }
      : {
          status: 'starting' as const,
          label: 'Not trusted',
          text: `${capitalized(certificateExpiryText(site.certificate_expires))}. Trust the local CA below.`,
        };

  return (
    <>
      <BackLink />
      <PageHeader
        title={site.domain}
        subtitle={<span className="mono">{site.url}</span>}
        actions={
          <>
            <Button icon={Copy} onClick={() => void copyUrl()}>
              Copy URL
            </Button>
            <Button
              variant="primary"
              icon={ExternalLink}
              disabled={busy}
              onClick={() =>
                void run(async () => `Opened ${await bridge.siteOpen(site.slug)} in your browser.`)
              }
            >
              Open
            </Button>
          </>
        }
      />
      {error && <ErrorBanner error={error} onDismiss={() => setError(null)} />}

      <Card title="Site" aria-label="Site" flush>
        <ul className="list">
          <ListRow
            icon={FolderOpen}
            title="Folder"
            subtitle={<span className="mono">{site.root}</span>}
            trailing={
              <>
                <Button
                  size="sm"
                  icon={FolderOpen}
                  disabled={busy}
                  onClick={() =>
                    void run(async () => {
                      await bridge.siteOpenFolder(site.slug);
                      return null;
                    })
                  }
                >
                  Open folder
                </Button>
                <Button
                  size="sm"
                  icon={Terminal}
                  disabled={busy}
                  onClick={() =>
                    void run(async () => {
                      await bridge.siteOpenTerminal(site.slug);
                      return null;
                    })
                  }
                >
                  Open terminal
                </Button>
              </>
            }
          />
          <ListRow
            icon={Code}
            title="PHP version"
            subtitle={
              site.php_installed
                ? site.front_controller
                  ? 'All requests go to index.php.'
                  : 'Files are served as they are; .php files run in PHP.'
                : `PHP ${site.php_line} is not installed, so the site answers 503. Pick an installed version.`
            }
            trailing={
              <select
                className="input input-sm"
                aria-label="PHP version"
                value={lines.includes(site.php_line) ? site.php_line : ''}
                disabled={busy}
                onChange={(event) => changeLine(event.target.value)}
              >
                {!lines.includes(site.php_line) && (
                  <option value="">PHP {site.php_line} (not installed)</option>
                )}
                {lines.map((option) => (
                  <option key={option} value={option}>
                    PHP {option}
                  </option>
                ))}
              </select>
            }
          />
          <ListRow
            icon={Lock}
            title={
              <>
                HTTPS <StatusPill status={https.status} label={https.label} />
              </>
            }
            subtitle={https.text}
          />
        </ul>
      </Card>

      <RepairCard bridge={bridge} title="Repair" />

      <Card aria-label="Remove" flush>
        <ul className="list">
          <ListRow
            title="Remove this site"
            subtitle="CK Dev stops serving it. Its folder and files are kept."
            trailing={
              <Button
                size="sm"
                variant="danger"
                icon={Trash}
                disabled={busy}
                onClick={() => void remove()}
              >
                Remove site
              </Button>
            }
          />
        </ul>
      </Card>
    </>
  );
}

function BackLink() {
  return (
    <a className="back-link" href={pageHref('sites')}>
      <ChevronLeft size={16} aria-hidden="true" />
      Sites
    </a>
  );
}

function capitalized(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

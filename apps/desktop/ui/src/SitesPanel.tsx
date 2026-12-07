import { useCallback, useEffect, useRef, useState } from 'react';
import type { Bridge, SiteInfo } from './bridge';
import { errorMessage } from './bridge/errors';
import { syncStatusLine, siteLineText } from './operation';

/**
 * The sites this profile serves: one row per site with its line badge and
 * actions, an add form, and the two explicit syncs (hosts, trust) with
 * their statuses. Store changes take effect at the next supervisor start,
 * and every action's notice says so.
 */
export function SitesPanel({ bridge }: { bridge: Bridge }) {
  const [sites, setSites] = useState<SiteInfo[]>([]);
  const [lines, setLines] = useState<string[]>([]);
  const [hosts, setHosts] = useState<string>('current');
  const [trust, setTrust] = useState<string>('not_installed');
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [slug, setSlug] = useState('');
  const [root, setRoot] = useState('');
  const [line, setLine] = useState('');
  const [frontController, setFrontController] = useState(false);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const requestRef = useRef(0);

  // Only the newest reply is applied, so a refresh that was already in
  // flight cannot overwrite the list an action just changed.
  const refresh = useCallback((): Promise<void> => {
    const request = ++requestRef.current;
    return Promise.all([
      bridge.sites(),
      bridge.installed(),
      bridge.hostsStatus(),
      bridge.trustStatus(),
    ]).then(
      ([found, installed, hostsStatus, trustStatus]) => {
        if (requestRef.current !== request) {
          return;
        }
        setSites(found);
        setHosts(hostsStatus.status);
        setTrust(trustStatus.status);
        // The PHP lines the installed runtimes spell, newest last.
        const foundLines = installed
          .filter((entry) => entry.name === 'php')
          .map((entry) => entry.version.split('.').slice(0, 2).join('.'))
          .filter((value, index, all) => all.indexOf(value) === index)
          .sort();
        setLines(foundLines);
        setLine((current) =>
          current === '' && foundLines.length > 0 ? foundLines[foundLines.length - 1] : current,
        );
      },
      (reason: unknown) => {
        if (requestRef.current === request) {
          setError(errorMessage(reason));
        }
      },
    );
  }, [bridge]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const run = useCallback(
    async (action: () => Promise<string>) => {
      if (busyRef.current) {
        return;
      }
      busyRef.current = true;
      setBusy(true);
      setNotice(null);
      setError(null);
      try {
        const message = await action();
        setNotice(message);
        await refresh();
      } catch (reason: unknown) {
        setError(errorMessage(reason));
      } finally {
        busyRef.current = false;
        setBusy(false);
      }
    },
    [refresh],
  );

  return (
    <section className="panel">
      <h2>Sites</h2>
      <p className="muted">
        Each site answers at <code>slug.test</code> on ports 8900 (HTTP) and 8443 (HTTPS). Store
        changes serve at the next supervisor start.
      </p>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {notice && (
        <p className="notice" role="status">
          {notice}
        </p>
      )}
      {sites.length > 0 ? (
        <table className="runtimes">
          <thead>
            <tr>
              <th>Domain</th>
              <th>PHP line</th>
              <th>Web root</th>
              <th>Actions</th>
            </tr>
          </thead>
          <tbody>
            {sites.map((site) => (
              <tr key={site.slug}>
                <td>{site.domain}</td>
                <td>
                  <select
                    aria-label={`PHP line for ${site.domain}`}
                    value={lines.includes(site.php_line) ? site.php_line : ''}
                    disabled={busy}
                    onChange={(event) =>
                      void run(async () => {
                        await bridge.siteLine(site.slug, event.target.value);
                        return `${site.domain} now runs PHP ${event.target.value}; the change serves at the next supervisor start.`;
                      })
                    }
                  >
                    {!lines.includes(site.php_line) && (
                      <option value="">{siteLineText(site)}</option>
                    )}
                    {lines.map((option) => (
                      <option key={option} value={option}>
                        {option}
                      </option>
                    ))}
                  </select>
                </td>
                <td title={site.root}>{site.root}</td>
                <td className="row-actions">
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() =>
                      void run(async () => {
                        await bridge.siteRemove(site.slug);
                        return `${site.domain} removed; sync the hosts file to take its line back out.`;
                      })
                    }
                  >
                    Remove
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : (
        <p className="muted">No sites yet.</p>
      )}
      <form
        className="install-form"
        onSubmit={(event) => {
          event.preventDefault();
          const chosenSlug = slug.trim();
          const chosenRoot = root.trim();
          const chosenLine = line.trim() || null;
          void run(async () => {
            const site = await bridge.siteAdd(chosenSlug, chosenRoot, chosenLine, frontController);
            return `${site.domain} added on ${siteLineText(site)}; it serves at the next supervisor start, and its hosts line lands with a sync.`;
          });
        }}
      >
        <label>
          Slug
          <input
            value={slug}
            onChange={(event) => setSlug(event.target.value)}
            pattern="[a-z0-9-]{1,63}"
            title="a-z, 0-9 and -, not starting or ending with -"
            placeholder="myapp"
            autoComplete="off"
            required
          />
        </label>
        <label>
          Web root
          <input
            value={root}
            onChange={(event) => setRoot(event.target.value)}
            placeholder="/home/you/code/myapp"
            autoComplete="off"
            required
          />
        </label>
        <label>
          PHP line
          <select value={line} onChange={(event) => setLine(event.target.value)}>
            {lines.length === 0 && <option value="">no PHP installed yet</option>}
            {lines.map((option) => (
              <option key={option} value={option}>
                {option}
              </option>
            ))}
          </select>
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={frontController}
            onChange={(event) => setFrontController(event.target.checked)}
          />
          Front controller
        </label>
        <button type="submit" disabled={busy}>
          Add site
        </button>
      </form>
      <div className="sync-rows">
        <p className="muted">{syncStatusLine('hosts', hosts)}</p>
        <button
          type="button"
          disabled={busy || hosts === 'current'}
          onClick={() =>
            void run(async () => {
              const result = await bridge.hostsSync();
              return syncStatusLine('hosts', result.status);
            })
          }
        >
          Sync hosts file
        </button>
        <p className="muted">{syncStatusLine('trust', trust)}</p>
        {trust === 'current' ? (
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              void run(async () => {
                const result = await bridge.trustRemove();
                return syncStatusLine('trust', result.status);
              })
            }
          >
            Remove CA from system store
          </button>
        ) : (
          <button
            type="button"
            disabled={busy || trust === 'not_installed'}
            onClick={() =>
              void run(async () => {
                const result = await bridge.trustSync();
                return syncStatusLine('trust', result.status);
              })
            }
          >
            Trust the local CA
          </button>
        )}
      </div>
    </section>
  );
}

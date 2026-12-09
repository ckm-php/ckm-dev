import { useEffect, useMemo, useRef, useState } from 'react';
import type { Bridge, LogLevel, LogSource } from '../bridge';
import { Button, EmptyState, ErrorBanner, PageHeader, Tabs, cx, useToast } from '../components';
import { FolderOpen, Pause, Play, ScrollText, Search } from '../components/icons';
import { logHref, pageHref } from '../nav';
import { mapError, type MappedError } from '../state/errorMap';
import {
  FOLLOW_MS,
  appendChunk,
  filterLines,
  formatSize,
  groupSources,
  viewFromTail,
  type LevelFilter,
  type LogView,
} from '../state/logView';

export interface LogsPageProps {
  bridge: Bridge;
  /** The log to open first (`#/logs?source=<id>`); null opens the first in the list. */
  initialSource: string | null;
}

const LEVEL_LABELS: Record<LogLevel, string> = {
  error: 'Error',
  warning: 'Warn',
  info: 'Info',
  debug: 'Debug',
};

/** How close to the bottom, in pixels, still counts as reading the newest lines. */
const BOTTOM_SLACK = 24;

/** The engine's, each service's and each site's logs, with search and Follow. */
export function LogsPage({ bridge, initialSource }: LogsPageProps) {
  const toast = useToast();
  const [sources, setSources] = useState<LogSource[] | null>(null);
  const [loaded, setLoaded] = useState<{ id: string; view: LogView } | null>(null);
  const [error, setError] = useState<MappedError | null>(null);
  const [following, setFollowing] = useState(true);
  const [level, setLevel] = useState<LevelFilter>('all');
  const [search, setSearch] = useState('');
  const offsetRef = useRef(0);
  const bodyRef = useRef<HTMLDivElement>(null);
  const atBottomRef = useRef(true);

  const selected = initialSource ?? sources?.[0]?.id ?? null;
  const source = sources?.find((entry) => entry.id === selected) ?? null;
  const known = source !== null;
  const loadedId = loaded?.id ?? null;

  useEffect(() => {
    let live = true;
    bridge.logSources().then(
      (list) => {
        if (live) setSources(list);
      },
      (reason: unknown) => {
        if (live) setError(mapError(reason));
      },
    );
    return () => {
      live = false;
    };
  }, [bridge]);

  // The end of the chosen log.
  useEffect(() => {
    if (selected === null || !known) return;
    let live = true;
    bridge.logTail(selected, null).then(
      (chunk) => {
        if (!live) return;
        offsetRef.current = chunk.offset;
        atBottomRef.current = true;
        setLoaded({ id: selected, view: viewFromTail(chunk) });
      },
      (reason: unknown) => {
        if (live) setError(mapError(reason));
      },
    );
    return () => {
      live = false;
    };
  }, [bridge, selected, known]);

  // Follow: one read every FOLLOW_MS while the window is visible, each after the last answered.
  useEffect(() => {
    if (!following || selected === null || loadedId !== selected) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const id = selected;
    function schedule() {
      timer = setTimeout(poll, FOLLOW_MS);
    }
    function poll() {
      if (!live) return;
      if (document.visibilityState !== 'visible') {
        schedule();
        return;
      }
      bridge.logRead(id, offsetRef.current).then(
        (chunk) => {
          if (!live) return;
          offsetRef.current = chunk.offset;
          setLoaded((current) =>
            current?.id === id ? { id, view: appendChunk(current.view, chunk) } : current,
          );
          schedule();
        },
        (reason: unknown) => {
          if (!live) return;
          setError(mapError(reason));
          setFollowing(false);
        },
      );
    }
    schedule();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [bridge, following, selected, loadedId]);

  const view = loaded?.id === selected ? loaded.view : null;
  const shown = useMemo(
    () => (view ? filterLines(view.lines, level, search) : []),
    [view, level, search],
  );

  // New lines keep the newest in sight while the reader is at the bottom.
  useEffect(() => {
    const body = bodyRef.current;
    if (body && atBottomRef.current) body.scrollTop = body.scrollHeight;
  }, [shown]);

  const onScroll = () => {
    const body = bodyRef.current;
    if (!body) return;
    atBottomRef.current = body.scrollHeight - body.scrollTop - body.clientHeight < BOTTOM_SLACK;
  };

  const openFolder = () => {
    bridge
      .openLogFolder()
      .catch((reason: unknown) => toast.show({ kind: 'danger', text: mapError(reason).text }));
  };

  const header = (
    <PageHeader
      title="Logs"
      subtitle="The CK Dev engine, each service and each site."
      actions={
        <Button icon={FolderOpen} onClick={openFolder}>
          Open log folder
        </Button>
      }
    />
  );
  const banner = error && <ErrorBanner error={error} onDismiss={() => setError(null)} />;

  if (sources === null) {
    return (
      <>
        {header}
        {banner}
      </>
    );
  }
  if (sources.length === 0) {
    return (
      <>
        {header}
        {banner}
        <EmptyState
          icon={ScrollText}
          title="No logs yet"
          hint="Logs appear once the engine has started."
        />
      </>
    );
  }

  return (
    <>
      {header}
      {banner}
      <div className="log-toolbar">
        <select
          className="input log-source"
          aria-label="Log"
          value={known ? (selected ?? '') : ''}
          onChange={(event) => {
            window.location.hash = logHref(event.target.value);
          }}
        >
          {!known && (
            <option value="" disabled>
              Choose a log
            </option>
          )}
          {groupSources(sources).map((group) => (
            <optgroup key={group.label} label={group.label}>
              {group.sources.map((entry) => (
                <option key={entry.id} value={entry.id}>
                  {entry.label} ({formatSize(entry.size)})
                </option>
              ))}
            </optgroup>
          ))}
        </select>
        <div className="log-search">
          <Search size={14} className="log-search-icon" aria-hidden="true" />
          <input
            className="input"
            type="search"
            placeholder="Search"
            aria-label="Search this log"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
          />
        </div>
        <Tabs
          label="Show levels"
          value={level}
          onChange={setLevel}
          options={[
            { value: 'all', label: 'All' },
            { value: 'warning', label: 'Warnings' },
            { value: 'error', label: 'Errors' },
          ]}
        />
        <Button
          icon={following ? Pause : Play}
          aria-pressed={following}
          disabled={!known}
          onClick={() => setFollowing((value) => !value)}
        >
          {following ? 'Pause' : 'Follow'}
        </Button>
      </div>

      {!known ? (
        <EmptyState
          icon={ScrollText}
          title="This log is not there yet"
          hint={
            selected?.startsWith('site:')
              ? "A site's logs start at the next engine start."
              : 'It may have been removed.'
          }
          action={
            <a className="btn btn-secondary btn-md" href={pageHref('logs')}>
              Show all logs
            </a>
          }
        />
      ) : (
        <>
          <p className="log-meta">
            {view === null
              ? 'Loading…'
              : `Showing ${shown.length} of ${view.lines.length} lines${
                  view.truncated
                    ? '. Older lines are left out: Open log folder has the whole file'
                    : ''
                }.`}
          </p>
          <div
            ref={bodyRef}
            className="log-body"
            role="log"
            aria-live="off"
            aria-label={`${source?.label ?? 'Log'} lines`}
            tabIndex={0}
            onScroll={onScroll}
          >
            {view !== null && shown.length === 0 && (
              <p className="log-empty">
                {view.lines.length === 0 ? 'This log is empty.' : 'No lines match.'}
              </p>
            )}
            {shown.map((line) => (
              <div
                key={line.key}
                className={cx('log-line', line.level && `log-line-${line.level}`)}
              >
                <span className={cx('log-level', line.level && `log-level-${line.level}`)}>
                  {line.level ? LEVEL_LABELS[line.level] : ''}
                </span>
                <span className="log-text">{line.text}</span>
              </div>
            ))}
          </div>
        </>
      )}
    </>
  );
}

//! One window per user and data folder (Unix). The first window holds
//! [`Paths::app_lock_file`] and listens on `app.sock`, a socket with the
//! supervisor socket's rules (0600 inside the 0700 `run/` folder, the
//! `/tmp` fallback for long paths, the peer's uid checked on both ends;
//! `ipc::endpoint` and `ipc::transport`). A second launch sends one `show`
//! frame ([`send_show`]) and exits; a second launch with `--background`
//! sends nothing.
//!
//! [`claim`] and [`send_show`] are async because the socket is tokio's
//! (`ipc::transport`); the window runs them on Tauri's runtime before it
//! builds the app, so the listener belongs to the runtime that later
//! serves it. [`Guard`] is `Send`: it moves into the task that serves it.
//! Dropping it removes the socket first, then releases the lock.
//!
//! Windows has no guard so far (D26): [`claim`] always answers
//! [`Claim::First`].

use crate::error::Result;
use crate::paths::Paths;

#[cfg(unix)]
pub(crate) use self::unix::AppLock;

/// The window's hold on the lock and the socket, released on drop.
#[derive(Debug)]
pub struct Guard {
    #[cfg(unix)]
    held: unix::Held,
}

/// What [`claim`] found.
#[derive(Debug)]
pub enum Claim {
    /// This launch is the window; keep the guard for the app's life.
    First(Guard),
    /// Another window of this user and data folder is open.
    Running,
}

/// Takes the lock and listens, or reports the window that holds it.
/// Creates the data folder's layout first, because the lock lives in
/// `run/`.
pub async fn claim(paths: &Paths) -> Result<Claim> {
    #[cfg(unix)]
    {
        unix::claim(paths).await
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        Ok(Claim::First(Guard {}))
    }
}

/// Asks the running window to show and focus itself. A window that holds
/// the lock but is not listening yet is retried for a moment.
pub async fn send_show(paths: &Paths) -> Result<()> {
    #[cfg(unix)]
    {
        unix::send_show(paths).await
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        Ok(())
    }
}

impl Guard {
    /// Waits for the next valid `show` frame from a second launch of this
    /// user. Connections from another uid, malformed or silent ones are
    /// dropped and the wait goes on; an error means the listener is gone.
    pub async fn next_show(&mut self) -> Result<()> {
        #[cfg(unix)]
        {
            unix::next_show(&mut self.held).await
        }
        #[cfg(not(unix))]
        {
            std::future::pending().await
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::fs::{File, TryLockError};
    use std::time::Duration;

    use serde::{Deserialize, Serialize};
    use tokio::time::{Instant, sleep, timeout};

    use super::{Claim, Guard};
    use crate::branding::DISPLAY_NAME;
    use crate::error::{Error, Result};
    use crate::ipc::FIRST_FRAME_TIMEOUT;
    use crate::ipc::endpoint::{Endpoint, Socket};
    use crate::ipc::transport::{Connection, Listener};
    use crate::layout;
    use crate::paths::Paths;

    /// Largest frame either end accepts; `{"op":"show"}` is 13 bytes.
    const MAX_FRAME_BYTES: u32 = 256;

    /// How long the serving loop pauses after a failed accept, so a lasting
    /// failure cannot keep a worker busy.
    const ACCEPT_RETRY: Duration = Duration::from_millis(100);

    /// How long a second launch keeps trying a window that holds the lock
    /// but has not bound its socket yet.
    const CONNECT_WAIT: Duration = Duration::from_secs(2);
    const CONNECT_RETRY: Duration = Duration::from_millis(50);

    /// The one message: `{"op":"show"}`. An empty struct variant, because
    /// serde ignores extra fields on a unit variant of an internally tagged
    /// enum even with `deny_unknown_fields`.
    #[derive(Debug, Serialize, Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    enum Request {
        Show {},
    }

    /// Proof that this process holds `run/app.lock`, so it is the one window
    /// of this data folder and may remove a stale `app.sock`. The file stays
    /// empty; dropping it releases the lock.
    #[derive(Debug)]
    pub(crate) struct AppLock {
        _file: File,
    }

    impl AppLock {
        /// Opens (creating 0600) and tries to lock `run/app.lock`;
        /// `Ok(None)` when another process holds it. The lock belongs to this
        /// open file (`flock`), so a second open in the same process is
        /// refused too; std opens it close-on-exec, so the supervisor the
        /// window spawns never holds it.
        fn try_acquire(paths: &Paths) -> Result<Option<Self>> {
            let path = paths.app_lock_file();
            let file = layout::private_file_options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|e| Error::io("open", &path, e))?;
            match file.try_lock() {
                Ok(()) => Ok(Some(Self { _file: file })),
                Err(TryLockError::WouldBlock) => Ok(None),
                Err(TryLockError::Error(e)) => Err(Error::io("lock", path, e)),
            }
        }
    }

    /// The listener and the lock that entitles it.
    #[derive(Debug)]
    pub(super) struct Held {
        /// `None` only once [`Drop`] has closed it.
        listener: Option<Listener>,
        _lock: AppLock,
    }

    impl Drop for Held {
        /// The socket goes first, while the lock is still held (only the
        /// holder may remove it); the lock field is dropped after this.
        fn drop(&mut self) {
            if let Some(listener) = self.listener.take() {
                // Best effort: a socket left behind is removed by the next
                // holder before it binds.
                let _ = listener.close();
            }
        }
    }

    pub(super) async fn claim(paths: &Paths) -> Result<Claim> {
        layout::ensure(paths)?;
        let Some(lock) = AppLock::try_acquire(paths)? else {
            return Ok(Claim::Running);
        };
        let endpoint = window_endpoint(paths)?;
        let listener = Listener::bind_window(&endpoint, &lock)?;
        Ok(Claim::First(Guard {
            held: Held {
                listener: Some(listener),
                _lock: lock,
            },
        }))
    }

    pub(super) async fn send_show(paths: &Paths) -> Result<()> {
        let endpoint = window_endpoint(paths)?;
        let deadline = Instant::now() + CONNECT_WAIT;
        let mut connection = loop {
            match Connection::open(&endpoint).await {
                Ok(connection) => break connection,
                Err(Error::SupervisorUnavailable { .. }) if Instant::now() < deadline => {
                    sleep(CONNECT_RETRY).await;
                }
                Err(Error::SupervisorUnavailable { .. }) => {
                    return Err(Error::Internal(format!(
                        "the open {DISPLAY_NAME} window does not answer"
                    )));
                }
                Err(error) => return Err(error),
            }
        };
        connection.send(&Request::Show {}, MAX_FRAME_BYTES).await?;
        // Stay connected until the window has read the frame and closed its
        // end: macOS cannot read the peer's credentials of a connection
        // whose client has already gone, so an early close loses the frame.
        let _ = timeout(CONNECT_WAIT, connection.recv::<Request>(MAX_FRAME_BYTES)).await;
        Ok(())
    }

    pub(super) async fn next_show(held: &mut Held) -> Result<()> {
        let Some(listener) = held.listener.as_mut() else {
            return Err(Error::Internal(format!(
                "the {DISPLAY_NAME} window no longer listens"
            )));
        };
        loop {
            let mut connection = match listener.accept().await {
                Ok(connection) => connection,
                // Another uid: its connection is already closed.
                Err(Error::PeerRejected) => continue,
                Err(_) => {
                    sleep(ACCEPT_RETRY).await;
                    continue;
                }
            };
            // One frame per connection, answered inline: only this user can
            // connect, and a silent one is dropped after the first-frame
            // limit. Malformed, oversized or empty connections are dropped.
            let received = timeout(
                FIRST_FRAME_TIMEOUT,
                connection.recv::<Request>(MAX_FRAME_BYTES),
            )
            .await;
            if let Ok(Ok(Some(Request::Show {}))) = received {
                return Ok(());
            }
        }
    }

    /// The window's socket for this data folder, which `claim` has laid
    /// out (`send_show` finds the folder there too, since the lock is in it).
    fn window_endpoint(paths: &Paths) -> Result<Endpoint> {
        Endpoint::locate_socket(&paths.data, Socket::App)?.ok_or_else(|| {
            Error::Internal(format!(
                "the data folder {} does not exist",
                paths.data.display()
            ))
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;
    use crate::ipc::endpoint::{Endpoint, Socket};
    use crate::paths::Profile;
    use crate::test_support::{self, TempDir};

    /// The second claim of one data folder is refused while the first
    /// holds it, and the second launch's `show` reaches the first. Dropping
    /// the guard removes the socket and frees the lock for the next window.
    #[test]
    fn a_second_window_is_refused_and_its_show_reaches_the_first() {
        // No other test may fork while the lock is held: a child would keep
        // it held after the drop below.
        let _spawns = test_support::spawn_guard();
        let root = TempDir::new("app");
        let paths = Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let Claim::First(mut guard) = claim(&paths).await.unwrap() else {
                panic!("nobody holds the window lock yet");
            };
            let endpoint = Endpoint::locate_socket(&paths.data, Socket::App)
                .unwrap()
                .unwrap();
            assert!(fs::symlink_metadata(&endpoint.address).is_ok());

            assert!(matches!(claim(&paths).await.unwrap(), Claim::Running));

            let (shown, sent) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(5), guard.next_show()),
                send_show(&paths)
            );
            sent.unwrap();
            shown.expect("the show frame arrives").unwrap();

            drop(guard);
            assert!(fs::symlink_metadata(&endpoint.address).is_err());
            if let Some(dir) = &endpoint.fallback_dir {
                assert!(fs::symlink_metadata(dir).is_err());
            }
            let Claim::First(again) = claim(&paths).await.unwrap() else {
                panic!("dropping the guard must release the lock");
            };
            drop(again);
        });
    }
}

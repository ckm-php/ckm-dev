//! One window per user and data folder: the first holds `run/app.lock` and listens on the window's
//! socket (Unix, `run/app.sock`) or pipe (Windows, `\\.\pipe\ck-dev-<SID>-<hash>-app`); a second
//! sends `show` ([`send_show`]) and exits. The lock decides who is first; the socket or pipe is
//! only the channel, so a squatted pipe name fails the claim instead of passing for a window.

use std::fs::{File, TryLockError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep, timeout};

use crate::branding::DISPLAY_NAME;
use crate::error::{Error, Result};
use crate::ipc::FIRST_FRAME_TIMEOUT;
use crate::ipc::endpoint::{Endpoint, Socket};
use crate::ipc::transport::{Connection, Listener};
use crate::layout;
use crate::paths::Paths;

/// `{"op":"show"}` is 13 bytes.
const MAX_FRAME_BYTES: u32 = 256;

/// Pause after a failed accept, so a lasting failure cannot spin.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// How long a second launch waits for the holder to bind its socket.
const CONNECT_WAIT: Duration = Duration::from_secs(2);
const CONNECT_RETRY: Duration = Duration::from_millis(50);

/// An empty struct variant, so `deny_unknown_fields` applies.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Show {},
}

/// The lock and socket, released on drop.
#[derive(Debug)]
pub struct Guard {
    /// `None` only once dropped.
    listener: Option<Listener>,
    _lock: AppLock,
}

impl Drop for Guard {
    /// The socket goes while the lock is still held.
    fn drop(&mut self) {
        if let Some(listener) = self.listener.take() {
            // A socket left behind is removed by the next holder.
            let _ = listener.close();
        }
    }
}

/// What [`claim`] found.
#[derive(Debug)]
pub enum Claim {
    First(Guard),
    Running,
}

/// Holding `run/app.lock` makes this the one window, allowed to remove a stale socket.
#[derive(Debug)]
pub(crate) struct AppLock {
    _file: File,
}

impl AppLock {
    /// `Ok(None)` when locked elsewhere. The lock is per open file (`flock`, `LockFileEx`) and std
    /// opens it non-inheritable, so the spawned supervisor never holds it. The file stays empty:
    /// the Windows lock is mandatory.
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

/// Takes the lock and listens, or reports that another window holds it. Must run inside a tokio
/// runtime with I/O.
pub async fn claim(paths: &Paths) -> Result<Claim> {
    layout::ensure(paths)?;
    let Some(lock) = AppLock::try_acquire(paths)? else {
        return Ok(Claim::Running);
    };
    let endpoint = window_endpoint(paths)?;
    let listener = Listener::bind_window(&endpoint, &lock)?;
    Ok(Claim::First(Guard {
        listener: Some(listener),
        _lock: lock,
    }))
}

/// Asks the running window to show itself, retrying while it is not yet listening.
pub async fn send_show(paths: &Paths) -> Result<()> {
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
    // Windows lets only the process the user just started take the foreground; `open` has
    // checked the window's user. Without it the window may only flash in the taskbar.
    #[cfg(windows)]
    let _ = connection.allow_server_foreground();
    connection.send(&Request::Show {}, MAX_FRAME_BYTES).await?;
    // Stay connected until the window closes: macOS cannot read the peer of a client that already
    // left, and Windows checks the client through its still-running process.
    let _ = timeout(CONNECT_WAIT, connection.recv::<Request>(MAX_FRAME_BYTES)).await;
    Ok(())
}

impl Guard {
    /// Waits for the next valid `show`; other users and bad frames are dropped. An error means the
    /// listener is gone.
    pub async fn next_show(&mut self) -> Result<()> {
        let Some(listener) = self.listener.as_mut() else {
            return Err(Error::Internal(format!(
                "the {DISPLAY_NAME} window no longer listens"
            )));
        };
        loop {
            let mut connection = match listener.accept().await {
                Ok(connection) => connection,
                Err(Error::PeerRejected) => continue,
                Err(_) => {
                    sleep(ACCEPT_RETRY).await;
                    continue;
                }
            };
            // One frame per connection; silent, malformed or oversized ones are dropped.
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
}

fn window_endpoint(paths: &Paths) -> Result<Endpoint> {
    Endpoint::locate_socket(&paths.data, Socket::App)?.ok_or_else(|| {
        Error::Internal(format!(
            "the data folder {} does not exist",
            paths.data.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::paths::Profile;
    use crate::test_support::{self, TempDir};

    fn profile(root: &TempDir) -> Paths {
        Paths {
            home: root.path().to_path_buf(),
            data: root.path().join("data"),
            profile: Profile::Isolated,
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn a_second_window_is_refused_and_its_show_reaches_the_first() {
        // A forked child would keep the lock held after the drop below.
        let _spawns = test_support::spawn_guard();
        let root = TempDir::new("app");
        let paths = profile(&root);
        runtime().block_on(async {
            let Claim::First(mut guard) = claim(&paths).await.unwrap() else {
                panic!("nobody holds the window lock yet");
            };
            let endpoint = Endpoint::locate_socket(&paths.data, Socket::App)
                .unwrap()
                .unwrap();
            #[cfg(unix)]
            assert!(std::fs::symlink_metadata(&endpoint.address).is_ok());
            #[cfg(windows)]
            assert!(endpoint.address.to_str().unwrap().ends_with("-app"));

            assert!(matches!(claim(&paths).await.unwrap(), Claim::Running));

            let (shown, sent) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(5), guard.next_show()),
                send_show(&paths)
            );
            sent.unwrap();
            shown.expect("the show frame arrives").unwrap();

            drop(guard);
            #[cfg(unix)]
            {
                assert!(std::fs::symlink_metadata(&endpoint.address).is_err());
                if let Some(dir) = &endpoint.fallback_dir {
                    assert!(std::fs::symlink_metadata(dir).is_err());
                }
            }
            #[cfg(windows)]
            assert!(matches!(
                Connection::open(&endpoint).await,
                Err(Error::SupervisorUnavailable { .. })
            ));
            let Claim::First(again) = claim(&paths).await.unwrap() else {
                panic!("dropping the guard must release the lock");
            };
            drop(again);
        });
    }

    /// Another user can create the pipe name first; the claim then fails. It has no client path, so
    /// an error (neither `First` nor `Running`) means it never connected to the squatter.
    #[cfg(windows)]
    #[test]
    fn a_squatted_pipe_name_fails_the_claim() {
        let _spawns = test_support::spawn_guard();
        let root = TempDir::new("app-squat");
        let paths = profile(&root);
        runtime().block_on(async {
            layout::ensure(&paths).unwrap();
            let endpoint = window_endpoint(&paths).unwrap();
            let squatter =
                ck_sys::windows::private_pipe_server(endpoint.address.to_str().unwrap(), true)
                    .unwrap();

            let error = claim(&paths).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("another process holds this name"),
                "{error}"
            );
            // The failed claim released the lock, so the window opens once the name is free.
            drop(squatter);
            let Claim::First(guard) = claim(&paths).await.unwrap() else {
                panic!("the lock must be free after a failed claim");
            };
            drop(guard);
        });
    }
}

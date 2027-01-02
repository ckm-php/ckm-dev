//! How the session watcher answers `WM_ENDSESSION`. Pure, so its rules are tested on every OS.

/// `ENDSESSION_LOGOFF` and `ENDSESSION_CLOSEAPP`; the Windows build checks them against
/// windows-sys.
const LOGOFF: usize = 0x8000_0000;
const CLOSE_APP: usize = 0x1;

#[cfg(windows)]
const _: () = {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ENDSESSION_CLOSEAPP, ENDSESSION_LOGOFF};
    assert!(LOGOFF == ENDSESSION_LOGOFF as usize);
    assert!(CLOSE_APP == ENDSESSION_CLOSEAPP as usize);
};

/// Why the session ends, from `WM_ENDSESSION`'s flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEnd {
    SignOut,
    ShutdownOrRestart,
    /// The Restart Manager closes the app, such as for an installer replacing its files.
    CloseApp,
}

/// `ending` is `WM_ENDSESSION`'s `wParam` and `flags` its `lParam`. `None` when the end was
/// cancelled: stop nothing. Any process on the desktop can send the message, but it can only ask
/// for the graceful stop the user's own processes can already request.
pub(crate) fn answer_end(ending: bool, flags: usize) -> Option<SessionEnd> {
    if !ending {
        return None;
    }
    Some(if flags & LOGOFF != 0 {
        SessionEnd::SignOut
    } else if flags & CLOSE_APP != 0 {
        SessionEnd::CloseApp
    } else {
        SessionEnd::ShutdownOrRestart
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ENDSESSION_CRITICAL`: a forced end, which changes nothing here.
    const CRITICAL: usize = 0x4000_0000;

    #[test]
    fn every_session_end_stops_and_a_cancelled_one_stops_nothing() {
        assert_eq!(answer_end(true, 0), Some(SessionEnd::ShutdownOrRestart));
        assert_eq!(
            answer_end(true, CRITICAL),
            Some(SessionEnd::ShutdownOrRestart)
        );
        assert_eq!(
            answer_end(true, LOGOFF | CRITICAL),
            Some(SessionEnd::SignOut)
        );
        assert_eq!(
            answer_end(true, LOGOFF | CLOSE_APP),
            Some(SessionEnd::SignOut)
        );
        assert_eq!(answer_end(true, CLOSE_APP), Some(SessionEnd::CloseApp));
        for flags in [0, LOGOFF, CLOSE_APP] {
            assert_eq!(answer_end(false, flags), None, "{flags:#x}");
        }
    }
}

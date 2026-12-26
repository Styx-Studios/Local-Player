//! Craft suite patch (W45): what `WM_QUERYENDSESSION` and `WM_ENDSESSION` say, and what they are
//! answered.

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ENDSESSION_CLOSEAPP, ENDSESSION_CRITICAL, ENDSESSION_LOGOFF, WM_ENDSESSION, WM_QUERYENDSESSION,
};

use crate::event::{SessionEndPhase, SessionEnding};

/// The event of a session-end message and the answer Windows gets for it; `None` for any other
/// message.
///
/// The answer never holds the session: `TRUE` to `WM_QUERYENDSESSION` (as `DefWindowProcW` gives),
/// 0 to `WM_ENDSESSION`.
pub(crate) fn decode(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<(SessionEnding, LRESULT)> {
    let (phase, answer) = match msg {
        WM_QUERYENDSESSION => (SessionEndPhase::Query, 1),
        WM_ENDSESSION if wparam != 0 => (SessionEndPhase::Ending, 0),
        WM_ENDSESSION => (SessionEndPhase::Cancelled, 0),
        _ => return None,
    };
    // `lParam` is a bit mask in the low 32 bits. `ENDSESSION_LOGOFF` is their sign bit, so on a
    // 64-bit system it may come sign-extended; the truncation drops that.
    let flags = lparam as u32;
    let ending = SessionEnding {
        phase,
        close_app: flags & ENDSESSION_CLOSEAPP != 0,
        critical: flags & ENDSESSION_CRITICAL != 0,
        log_off: flags & ENDSESSION_LOGOFF != 0,
    };
    Some((ending, answer))
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ENDSESSION_CLOSEAPP, ENDSESSION_CRITICAL, ENDSESSION_LOGOFF, WM_CLOSE, WM_ENDSESSION,
        WM_QUERYENDSESSION,
    };

    use super::decode;
    use crate::event::SessionEndPhase::{Cancelled, Ending, Query};
    use crate::event::SessionEnding;

    #[test]
    fn session_end_messages_decode() {
        let logoff = ENDSESSION_LOGOFF as isize;
        let logoff_sign_extended = ENDSESSION_LOGOFF as i32 as isize;
        let critical = ENDSESSION_CRITICAL as isize;
        let close_app = ENDSESSION_CLOSEAPP as isize;
        // (message, wParam, lParam) -> (phase, close_app, critical, log_off), answer
        let table = [
            ((WM_QUERYENDSESSION, 0, 0), (Query, false, false, false), 1),
            // `wParam` means nothing in the query.
            ((WM_QUERYENDSESSION, 1, 0), (Query, false, false, false), 1),
            ((WM_QUERYENDSESSION, 0, logoff), (Query, false, false, true), 1),
            ((WM_QUERYENDSESSION, 0, logoff_sign_extended), (Query, false, false, true), 1),
            ((WM_QUERYENDSESSION, 0, critical), (Query, false, true, false), 1),
            ((WM_QUERYENDSESSION, 0, close_app), (Query, true, false, false), 1),
            ((WM_ENDSESSION, 1, 0), (Ending, false, false, false), 0),
            ((WM_ENDSESSION, 1, logoff | critical), (Ending, false, true, true), 0),
            // Any non-zero `wParam` is `TRUE`.
            ((WM_ENDSESSION, 2, close_app), (Ending, true, false, false), 0),
            ((WM_ENDSESSION, 0, 0), (Cancelled, false, false, false), 0),
            ((WM_ENDSESSION, 0, logoff), (Cancelled, false, false, true), 0),
            // A flag this code does not know changes nothing.
            ((WM_ENDSESSION, 1, 0x10), (Ending, false, false, false), 0),
        ];
        for ((msg, wparam, lparam), (phase, close_app, critical, log_off), answer) in table {
            assert_eq!(
                decode(msg, wparam, lparam),
                Some((SessionEnding { phase, close_app, critical, log_off }, answer)),
                "message {msg:#x}, wParam {wparam}, lParam {lparam:#x}"
            );
        }
        assert_eq!(decode(WM_CLOSE, 0, 0), None);
    }
}

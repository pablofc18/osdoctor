//! sd-bus (libsystemd) backend for the Services checks. Compiled only with the
//! `libsystemd` cargo feature.
//! Queries the systemd manager directly over D-Bus instead of shelling out to
//! systemctl:
//!
//!   org.freedesktop.systemd1 / /org/freedesktop/systemd1
//!   org.freedesktop.systemd1.Manager.ListUnitsFiltered(in as states)
//!
//! with states = ["failed"], which returns an array of unit structs whose first
//! field is the unit name.

use super::services::{Query, QueryStatus, Scope, DETAIL_CAP};
use crate::util::exec::DEFAULT_TIMEOUT;
use crate::util::strings::Detail;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_uint};
use std::ptr;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[repr(C)]
struct SdBus {
    _private: [u8; 0],
}

#[repr(C)]
struct SdBusMessage {
    _private: [u8; 0],
}

/// Mirrors `sd_bus_error` from sd-bus-protocol.h.
#[repr(C)]
struct SdBusError {
    name: *const c_char,
    message: *const c_char,
    need_free: c_int,
}

const SD_BUS_TYPE_ARRAY: c_char = b'a' as c_char;
const UNIT_STRUCT: &[u8] = b"(ssssssouso)\0";

#[link(name = "systemd")]
extern "C" {
    fn sd_bus_open_system(ret: *mut *mut SdBus) -> c_int;
    fn sd_bus_open_user(ret: *mut *mut SdBus) -> c_int;
    fn sd_bus_set_method_call_timeout(bus: *mut SdBus, usec: u64) -> c_int;
    fn sd_bus_flush_close_unref(bus: *mut SdBus) -> *mut SdBus;
    fn sd_bus_call_method(
        bus: *mut SdBus,
        destination: *const c_char,
        path: *const c_char,
        interface: *const c_char,
        member: *const c_char,
        ret_error: *mut SdBusError,
        ret_reply: *mut *mut SdBusMessage,
        types: *const c_char,
        ...
    ) -> c_int;
    fn sd_bus_message_enter_container(
        m: *mut SdBusMessage,
        type_: c_char,
        contents: *const c_char,
    ) -> c_int;
    fn sd_bus_message_read(m: *mut SdBusMessage, types: *const c_char, ...) -> c_int;
    fn sd_bus_message_exit_container(m: *mut SdBusMessage) -> c_int;
    fn sd_bus_message_unref(m: *mut SdBusMessage) -> *mut SdBusMessage;
    fn sd_bus_error_free(e: *mut SdBusError);
}

fn cstr(bytes: &'static [u8]) -> *const c_char {
    debug_assert_eq!(bytes.last(), Some(&0));
    bytes.as_ptr().cast()
}

/// Owns the bus connection, reply and error, releasing them on drop, so every
/// early return cleans up.
struct Session {
    bus: *mut SdBus,
    reply: *mut SdBusMessage,
    err: SdBusError,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: each pointer is either null (all three functions accept
        // NULL) or was returned by sd-bus and is released exactly once here.
        unsafe {
            sd_bus_error_free(&mut self.err);
            sd_bus_message_unref(self.reply);
            sd_bus_flush_close_unref(self.bus);
        }
    }
}

fn status_only(status: QueryStatus) -> Query {
    Query {
        status,
        count: 0,
        detail: String::new(),
    }
}

/// Run `f` on a worker thread and wait at most `timeout` for its value.
/// Returns None when the deadline passes or the worker dies without a value;
/// a worker still running then is left behind and ends with the process.
///
/// sd-bus cannot be bounded from inside: its handshake waits up to 90 s
/// (BUS_AUTH_TIMEOUT) and `sd_bus_call` finishes the connection before its call
/// timeout starts, so a bus that accepts and never answers holds the caller.
fn run_with_deadline<T, F>(timeout: Duration, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("sd-bus".into())
        .spawn(move || {
            // The receiver is gone once the deadline passed; nobody needs the value.
            let _ = tx.send(f());
        })
        .ok()?;
    rx.recv_timeout(timeout).ok()
}

/// Query failed units for `scope` over sd-bus, for at most
/// [`DEFAULT_TIMEOUT`]. A missing user bus is the normal "no user session"
/// case (NoSession -> Skip); a missing system bus or a method-call/reply
/// failure is a hard error (Unavailable), which makes the caller fall back to
/// systemctl. A bus that does not answer in time is TimedOut and is not
/// retried with systemctl, so a scope never costs more than the deadline.
pub fn query(scope: Scope) -> Query {
    run_with_deadline(DEFAULT_TIMEOUT, move || query_blocking(scope))
        .unwrap_or_else(|| status_only(QueryStatus::TimedOut))
}

/// The query itself. It may block far longer than the deadline, so it runs
/// only on the worker thread of [`query`], which owns every handle it makes.
fn query_blocking(scope: Scope) -> Query {
    let mut s = Session {
        bus: ptr::null_mut(),
        reply: ptr::null_mut(),
        err: SdBusError {
            name: ptr::null(),
            message: ptr::null(),
            need_free: 0,
        },
    };

    // SAFETY: plain FFI calls into libsystemd following the sd-bus API
    // contract; every out-pointer refers to a live field of `s`, all strings
    // are NUL-terminated literals, and variadic arguments match `types`.
    unsafe {
        let r = match scope {
            Scope::System => sd_bus_open_system(&mut s.bus),
            Scope::User => sd_bus_open_user(&mut s.bus),
        };
        if r < 0 {
            return status_only(match scope {
                Scope::User => QueryStatus::NoSession,
                Scope::System => QueryStatus::Unavailable,
            });
        }

        // Lets the worker end by itself once connected; the deadline above
        // covers the part this timeout does not.
        // SAFETY: `s.bus` was just opened successfully and is still owned by `s`.
        sd_bus_set_method_call_timeout(s.bus, DEFAULT_TIMEOUT.as_micros() as u64);

        let r = sd_bus_call_method(
            s.bus,
            cstr(b"org.freedesktop.systemd1\0"),
            cstr(b"/org/freedesktop/systemd1\0"),
            cstr(b"org.freedesktop.systemd1.Manager\0"),
            cstr(b"ListUnitsFiltered\0"),
            &mut s.err,
            &mut s.reply,
            cstr(b"as\0"),
            1 as c_uint,
            cstr(b"failed\0"),
        );
        if r == -libc::ETIMEDOUT {
            // The call timeout is as long as the caller's deadline and can win
            // the race; falling back here would add a second wait.
            return status_only(QueryStatus::TimedOut);
        }
        if r < 0 {
            return status_only(QueryStatus::Unavailable);
        }

        if sd_bus_message_enter_container(s.reply, SD_BUS_TYPE_ARRAY, cstr(UNIT_STRUCT)) < 0 {
            return status_only(QueryStatus::Unavailable);
        }

        let mut detail = Detail::new(DETAIL_CAP);
        let mut count = 0;
        let r = loop {
            let mut name: *const c_char = ptr::null();
            let mut description: *const c_char = ptr::null();
            let mut load_state: *const c_char = ptr::null();
            let mut active_state: *const c_char = ptr::null();
            let mut sub_state: *const c_char = ptr::null();
            let mut following: *const c_char = ptr::null();
            let mut unit_path: *const c_char = ptr::null();
            let mut job_id: u32 = 0;
            let mut job_type: *const c_char = ptr::null();
            let mut job_path: *const c_char = ptr::null();
            let r = sd_bus_message_read(
                s.reply,
                cstr(UNIT_STRUCT),
                &mut name,
                &mut description,
                &mut load_state,
                &mut active_state,
                &mut sub_state,
                &mut following,
                &mut unit_path,
                &mut job_id,
                &mut job_type,
                &mut job_path,
            );
            if r <= 0 {
                break r;
            }
            count += 1;
            if !name.is_null() {
                // `name` borrows from the reply, which outlives this loop.
                detail.append(&CStr::from_ptr(name).to_string_lossy());
            }
        };
        if r < 0 {
            return status_only(QueryStatus::Unavailable); // malformed reply
        }
        sd_bus_message_exit_container(s.reply);

        Query {
            status: QueryStatus::Ok,
            count,
            detail: detail.into_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn deadline_returns_none_when_the_closure_blocks() {
        let (release, blocked) = mpsc::channel::<()>();
        let started = Instant::now();
        let got = run_with_deadline(Duration::from_millis(100), move || {
            // Bounded, so a helper that ignores its deadline fails the
            // assertion below instead of hanging the suite.
            let _ = blocked.recv_timeout(Duration::from_secs(3));
            7
        });
        assert_eq!(got, None);
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(release);
    }

    #[test]
    fn deadline_returns_the_value_of_a_fast_closure() {
        assert_eq!(run_with_deadline(Duration::from_secs(5), || 7), Some(7));
    }
}

//! libalpm backend for the orphan-package check. Compiled only with the
//! `libalpm` cargo feature.
//! Reads the local pacman database directly instead of shelling out to
//! `pacman -Qdtq`. A package is an orphan when it was installed as a dependency
//! and nothing (neither a hard dependency nor an optional one) still requires
//! it - the same set `pacman -Qdt` reports.

use super::packages::{Query, QueryStatus, DETAIL_CAP};
use crate::util::exec::{capture_with_inherited_stdin, Exit, DEFAULT_TIMEOUT};
use crate::util::strings::Detail;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::process::Command;

#[repr(C)]
struct AlpmHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct AlpmDb {
    _private: [u8; 0],
}

#[repr(C)]
struct AlpmPkg {
    _private: [u8; 0],
}

/// Mirrors `alpm_list_t` from alpm_list.h.
#[repr(C)]
struct AlpmList {
    data: *mut c_void,
    prev: *mut AlpmList,
    next: *mut AlpmList,
}

/// `ALPM_PKG_REASON_DEPEND` from alpm.h.
const ALPM_PKG_REASON_DEPEND: c_int = 1;

#[link(name = "alpm")]
extern "C" {
    fn alpm_initialize(
        root: *const c_char,
        dbpath: *const c_char,
        err: *mut c_int,
    ) -> *mut AlpmHandle;
    fn alpm_errno(handle: *mut AlpmHandle) -> c_int;
    fn alpm_release(handle: *mut AlpmHandle) -> c_int;
    fn alpm_get_localdb(handle: *mut AlpmHandle) -> *mut AlpmDb;
    fn alpm_db_get_valid(db: *mut AlpmDb) -> c_int;
    fn alpm_db_get_pkgcache(db: *mut AlpmDb) -> *mut AlpmList;
    fn alpm_list_next(list: *const AlpmList) -> *mut AlpmList;
    fn alpm_list_free(list: *mut AlpmList);
    fn alpm_list_free_inner(list: *mut AlpmList, f: Option<unsafe extern "C" fn(*mut c_void)>);
    fn alpm_pkg_get_reason(pkg: *mut AlpmPkg) -> c_int;
    fn alpm_pkg_get_name(pkg: *mut AlpmPkg) -> *const c_char;
    fn alpm_pkg_compute_requiredby(pkg: *mut AlpmPkg) -> *mut AlpmList;
    fn alpm_pkg_compute_optionalfor(pkg: *mut AlpmPkg) -> *mut AlpmList;
}

/// Releases the libalpm handle on drop, so every early return cleans up.
struct Handle(*mut AlpmHandle);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is non-null (checked at construction) and
        // released exactly once.
        unsafe {
            alpm_release(self.0);
        }
    }
}

/// Free a list of malloc'd strings, as alpm.h's FREELIST macro does.
///
/// SAFETY: `list` must be null or a list returned by libalpm whose node data
/// was allocated with malloc and is owned by the caller.
unsafe fn free_list(list: *mut AlpmList) {
    alpm_list_free_inner(list, Some(libc::free));
    alpm_list_free(list);
}

fn unavailable() -> Query {
    Query {
        status: QueryStatus::Unavailable,
        count: 0,
        detail: String::new(),
    }
}

fn configured_paths() -> Option<(CString, CString)> {
    // The protected worker already has null stdin; reopening /dev/null for
    // writing fails on its read-only mounts.
    let result = capture_with_inherited_stdin(
        Command::new("pacman-conf").args(["RootDir", "DBPath"]),
        DEFAULT_TIMEOUT,
    );
    if result.exit != Exit::Code(0) || !result.stderr.is_empty() {
        return None;
    }
    let mut lines = result.stdout.lines();
    let root = lines.next()?.strip_prefix("RootDir = ")?;
    let db = lines.next()?.strip_prefix("DBPath = ")?;
    if lines.next().is_some() || !root.starts_with('/') || !db.starts_with('/') {
        return None;
    }
    Some((CString::new(root).ok()?, CString::new(db).ok()?))
}

/// Enumerate orphan packages by reading the local pacman DB via libalpm.
/// Returns Unavailable when configuration or the database cannot be resolved,
/// so the caller falls back to pacman.
pub fn query() -> Query {
    let Some((root, dbpath)) = configured_paths() else {
        return unavailable();
    };
    // SAFETY: plain FFI calls into libalpm following its API contract. The
    // package cache is owned by the handle (not freed here); the lists from
    // compute_requiredby/optionalfor are owned by us and freed with
    // free_list. Package names borrow from the cache, which outlives the loop.
    unsafe {
        let mut err: c_int = 0;
        let raw = alpm_initialize(root.as_ptr(), dbpath.as_ptr(), &mut err);
        if raw.is_null() {
            return unavailable();
        }
        let handle = Handle(raw);

        let db = alpm_get_localdb(handle.0);
        if db.is_null() || alpm_db_get_valid(db) != 0 {
            return unavailable();
        }

        let mut detail = Detail::new(DETAIL_CAP);
        let mut count = 0;
        let mut node = alpm_db_get_pkgcache(db);
        if node.is_null() && alpm_errno(handle.0) != 0 {
            return unavailable();
        }
        while !node.is_null() {
            let pkg = (*node).data as *mut AlpmPkg;
            node = alpm_list_next(node);
            if alpm_pkg_get_reason(pkg) != ALPM_PKG_REASON_DEPEND {
                continue;
            }
            let requiredby = alpm_pkg_compute_requiredby(pkg);
            let required_error = requiredby.is_null() && alpm_errno(handle.0) != 0;
            let optionalfor = alpm_pkg_compute_optionalfor(pkg);
            let optional_error = optionalfor.is_null() && alpm_errno(handle.0) != 0;
            let is_orphan = requiredby.is_null() && optionalfor.is_null();
            free_list(requiredby);
            free_list(optionalfor);
            if required_error || optional_error {
                return unavailable();
            }
            if !is_orphan {
                continue;
            }
            count += 1;
            let name = alpm_pkg_get_name(pkg);
            if name.is_null() {
                return unavailable();
            }
            detail.append(&CStr::from_ptr(name).to_string_lossy());
        }
        drop(handle);

        Query {
            status: QueryStatus::Ok,
            count,
            detail: detail.into_string(),
        }
    }
}

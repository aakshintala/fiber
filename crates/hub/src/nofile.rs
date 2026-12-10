//! Arithmetic for raising the hub's open-file soft limit.

use std::io;

use rustix::process::Rlimit;

/// Picks a soft limit that is no lower than the current limit.
pub(crate) fn pick_new_soft(
    hard: Option<u64>,
    cap: Option<u64>,
    current: Option<u64>,
) -> Option<u64> {
    let target = match (hard, cap) {
        (Some(hard), Some(cap)) => Some(hard.min(cap)),
        (Some(hard), None) => Some(hard),
        (None, Some(cap)) => Some(cap),
        (None, None) => None,
    }?;

    if current.is_none() || current >= Some(target) {
        None
    } else {
        Some(target)
    }
}

/// Raises the current soft limit without changing its hard maximum.
pub(crate) fn raise_with(
    get: impl Fn() -> Rlimit,
    cap: impl Fn() -> Option<u64>,
    set: impl Fn(Rlimit) -> io::Result<()>,
    warn: impl Fn(String),
) {
    let limits = get();
    let Some(target) = pick_new_soft(limits.maximum, cap(), limits.current) else {
        return;
    };
    if let Err(error) = set(Rlimit {
        current: Some(target),
        maximum: limits.maximum,
    }) {
        warn(error.to_string());
    }
}

/// Raises the hub process's open-file soft limit, warning rather than failing startup.
pub(crate) fn raise(diag: &log::diag::Diag) {
    #[cfg(target_os = "macos")]
    let cap: fn() -> Option<u64> = macos_cap;
    #[cfg(not(target_os = "macos"))]
    let cap: fn() -> Option<u64> = || None;

    raise_with(
        || rustix::process::getrlimit(rustix::process::Resource::Nofile),
        cap,
        |limits| {
            rustix::process::setrlimit(rustix::process::Resource::Nofile, limits)
                .map_err(std::io::Error::from)
        },
        |message| diag.line(log::diag::Severity::Warn, None, "nofile_limit", &message),
    );
}

#[cfg(target_os = "macos")]
// Mutants run on Linux, where this macOS-only function is not compiled.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "the macOS sysctl calls and sysconf fallback read the system open-file limit"
)]
pub(crate) fn macos_cap() -> Option<u64> {
    let name = b"kern.maxfilesperproc\0";
    let sysctl = || {
        let mut size = 0;
        // SAFETY: `name` is nul-terminated, and a null output buffer requests
        // only the size; `size` is a valid writable length pointer.
        let queried = unsafe {
            libc::sysctlbyname(
                name.as_ptr().cast(),
                std::ptr::null_mut(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if queried != 0 || size != std::mem::size_of::<libc::c_int>() {
            return None;
        }

        let mut value: libc::c_int = 0;
        let mut read_size = std::mem::size_of_val(&value);
        // SAFETY: `value` is a writable c_int, `read_size` matches its size,
        // and the null new-value pointer requests no sysctl change.
        let read = unsafe {
            libc::sysctlbyname(
                name.as_ptr().cast(),
                (&mut value as *mut libc::c_int).cast(),
                &mut read_size,
                std::ptr::null_mut(),
                0,
            )
        };
        if read != 0 || read_size != std::mem::size_of::<libc::c_int>() {
            return None;
        }
        u64::try_from(value).ok().filter(|value| *value > 0)
    };

    sysctl().or_else(|| {
        // SAFETY: `_SC_OPEN_MAX` is a valid limit query and `sysconf` takes no pointers.
        let value = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        u64::try_from(value).ok().filter(|value| *value > 0)
    })
}

#[cfg(test)]
#[path = "nofile_tests.rs"]
mod tests;

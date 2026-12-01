//! Keep an externally sent SIGSEGV fatal without replacing V8's handler for
//! synchronous faults.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

use libc::{c_int, c_void};

static V8_HANDLER: AtomicUsize = AtomicUsize::new(0);

type SignalHandler = unsafe extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void);

/// Installs a wrapper around V8's SIGSEGV handler.
///
/// V8's handler resets SIGSEGV to its default disposition and returns. That
/// works for a synchronous memory fault, which faults again on return, but an
/// externally sent SIGSEGV has no faulting instruction to retry and is
/// consumed. For an asynchronously generated SIGSEGV, this wrapper restores
/// the default disposition and sends the signal again. Synchronous faults
/// still go to V8's handler.
pub fn preserve_external_sigsegv() -> io::Result<()> {
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    if unsafe { libc::sigaction(libc::SIGSEGV, std::ptr::null(), &mut action) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if action.sa_flags & libc::SA_SIGINFO == 0
        || action.sa_sigaction == libc::SIG_DFL
        || action.sa_sigaction == libc::SIG_IGN
    {
        return Err(io::Error::other(
            "V8's SIGSEGV handler is not installed with siginfo",
        ));
    }

    V8_HANDLER.store(action.sa_sigaction, Ordering::Release);
    action.sa_sigaction = external_sigsegv as *const () as libc::sighandler_t;
    if unsafe { libc::sigaction(libc::SIGSEGV, &action, std::ptr::null_mut()) } == 0 {
        Ok(())
    } else {
        V8_HANDLER.store(0, Ordering::Release);
        Err(io::Error::last_os_error())
    }
}

unsafe extern "C" fn external_sigsegv(
    signal: c_int,
    information: *mut libc::siginfo_t,
    context: *mut c_void,
) {
    // POSIX reserves non-positive si_code values for signals raised by
    // software; positive values describe synchronous hardware faults.
    let code = unsafe { information.as_ref().map_or(0, |info| info.si_code) };
    if code <= 0 {
        unsafe {
            reraise_with_default(signal);
        }
        return;
    }

    let handler = V8_HANDLER.load(Ordering::Acquire);
    if handler == 0 {
        unsafe {
            reraise_with_default(signal);
        }
        return;
    }

    let handler: SignalHandler = unsafe { std::mem::transmute(handler) };
    unsafe {
        handler(signal, information, context);
    }
}

unsafe fn reraise_with_default(signal: c_int) {
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = libc::SIG_DFL;
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0
            || libc::kill(libc::getpid(), signal) != 0
        {
            libc::_exit(128 + signal);
        }
    }
}

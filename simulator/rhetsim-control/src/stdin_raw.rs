//! Raw stdin reads kept in sync with `poll(2)`.

use std::io;
use std::os::fd::RawFd;

/// Read up to `buf.len()` bytes directly from `fd`.
///
/// Callers gate reads with `poll(2)` on the same descriptor. Going straight to
/// `read(2)` avoids `std::io::stdin()`'s internal buffering: a short read must
/// not leave prefetched bytes in user space where another `poll(fd)` would not
/// observe them.
pub fn read_fd_raw(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        // SAFETY: `buf` points to `buf.len()` writable bytes for the duration
        // of the call, and `fd` is a valid descriptor supplied by the caller.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Ok(n as usize);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
}

/// Read up to `buf.len()` bytes directly from stdin.
pub fn read_stdin_raw(buf: &mut [u8]) -> io::Result<usize> {
    read_fd_raw(libc::STDIN_FILENO, buf)
}

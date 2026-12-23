//! Raw stdin reads kept in sync with `poll(2)`.

use std::io;
use std::os::fd::RawFd;

/// Read up to `buf.len()` bytes directly from `fd`.
///
/// Callers gate reads with `poll(2)` on the same descriptor. Going straight to
/// `read(2)` avoids `std::io::stdin()`'s internal buffering: a short read must
/// not leave prefetched bytes in user space where another `poll(fd)` would not
/// observe them.
fn read_fd_raw(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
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

#[cfg(test)]
mod tests {
    use super::read_fd_raw;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    #[test]
    fn reads_large_burst_in_small_chunks_without_loss() {
        let mut fds = [0i32; 2];
        // SAFETY: `fds` provides storage for the two descriptors created by
        // pipe(2).
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: the pipe(2) descriptors are fresh and owned exclusively here.
        let (read_fd, write_fd) =
            unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let payload: Vec<u8> = (0..200u8).collect();
        {
            let mut writer = std::fs::File::from(write_fd);
            writer.write_all(&payload).expect("write pipe burst");
        }

        let reader = std::fs::File::from(read_fd);
        let mut got = Vec::new();
        let mut chunk = [0u8; 64];
        loop {
            let n = read_fd_raw(reader.as_raw_fd(), &mut chunk).expect("read pipe chunk");
            if n == 0 {
                break;
            }
            got.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(got, payload);
    }
}

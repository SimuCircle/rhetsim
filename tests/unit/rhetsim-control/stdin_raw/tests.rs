//! Raw stdin descriptor read seam tests.

use rhetsim_control::stdin_raw::read_fd_raw;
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

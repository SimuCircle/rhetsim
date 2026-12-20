//! Interactive stdin input mode and reader thread.

use rhetsim_core::host::ConsoleIo;
use rhetsim_core::sync::MutexExt;
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum InputMode {
    Console,
    Monitor,
}

pub(super) struct InputState {
    pub(super) mode: InputMode,
    pub(super) line: String,
    pub(super) lines: VecDeque<String>,
    pub(super) quit: bool,
    pub(super) eof: bool,
}

pub(super) type SharedInput = Arc<Mutex<InputState>>;

pub(super) fn current_mode(shared: &SharedInput) -> InputMode {
    shared.lock_or_recover().mode
}

pub(super) fn take_input(shared: &SharedInput) -> (Vec<String>, bool, bool) {
    let mut state = shared.lock_or_recover();
    let lines = state.lines.drain(..).collect();
    (lines, state.quit, state.eof)
}

pub(super) fn spawn_stdin(shared: SharedInput, console: Option<Arc<dyn ConsoleIo>>, stdio: bool) {
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 128];
        let mut ctrl_a = false;
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    let mut state = shared.lock_or_recover();
                    state.eof = true;
                    break;
                }
                Ok(n) => {
                    if !stdio {
                        if let Some(console) = &console {
                            console.push_input(&buf[..n]);
                        }
                        continue;
                    }
                    for &byte in &buf[..n] {
                        if ctrl_a {
                            ctrl_a = false;
                            match byte {
                                b'c' | b'C' => {
                                    if console.is_some() {
                                        let mut state = shared.lock_or_recover();
                                        state.mode = match state.mode {
                                            InputMode::Console => InputMode::Monitor,
                                            InputMode::Monitor => InputMode::Console,
                                        };
                                    }
                                }
                                b'x' | b'X' => {
                                    let mut state = shared.lock_or_recover();
                                    state.quit = true;
                                    return;
                                }
                                _ => {
                                    if let Some(console) = &console {
                                        console.push_input(&[0x01, byte]);
                                    }
                                }
                            }
                            continue;
                        }
                        if byte == 0x01 {
                            ctrl_a = true;
                            continue;
                        }
                        let monitor = shared.lock_or_recover().mode == InputMode::Monitor;
                        if monitor {
                            let mut state = shared.lock_or_recover();
                            match byte {
                                b'\r' | b'\n' => {
                                    let line = std::mem::take(&mut state.line);
                                    if !line.trim().is_empty() {
                                        state.lines.push_back(line);
                                    }
                                }
                                0x7f | 0x08 => {
                                    state.line.pop();
                                }
                                0x03 => state.line.clear(),
                                0x04 => {
                                    state.quit = true;
                                    return;
                                }
                                byte if (0x20..0x7f).contains(&byte) => {
                                    state.line.push(byte as char);
                                }
                                _ => {}
                            }
                        } else if let Some(console) = &console {
                            console.push_input(&[byte]);
                        }
                    }
                }
                Err(_) => {
                    let mut state = shared.lock_or_recover();
                    state.eof = true;
                    break;
                }
            }
        }
    });
}

use std::io::{self, IsTerminal, Read, Write};
use std::process::{Command, Stdio};

use crate::error::PwrctlError;

#[derive(Debug, Clone)]
pub struct SelectOption<T> {
    pub label: String,
    pub value: T,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum KeyEvent {
    Up,
    Down,
    Enter,
    Cancel,
    Other,
}

struct RawTerminalGuard {
    saved_state: String,
}

impl RawTerminalGuard {
    fn enter() -> Result<Self, PwrctlError> {
        let out = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .map_err(|err| PwrctlError::CommandFailed {
                program: "stty".to_string(),
                detail: err.to_string(),
            })?;
        if !out.status.success() {
            return Err(PwrctlError::CommandFailed {
                program: "stty".to_string(),
                detail: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        let saved_state = String::from_utf8_lossy(&out.stdout).trim().to_string();

        let status = Command::new("stty")
            .args(["-icanon", "-echo", "-isig", "min", "1", "time", "0"])
            .stdin(Stdio::inherit())
            .status()
            .map_err(|err| PwrctlError::CommandFailed {
                program: "stty".to_string(),
                detail: err.to_string(),
            })?;
        if !status.success() {
            return Err(PwrctlError::CommandFailed {
                program: "stty".to_string(),
                detail: "failed to enable raw terminal mode".to_string(),
            });
        }

        let mut stdout = io::stdout();
        let _ = stdout.write_all(b"\x1b[?25l");
        let _ = stdout.flush();

        Ok(Self { saved_state })
    }
}

impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        let _ = Command::new("stty")
            .arg(&self.saved_state)
            .stdin(Stdio::inherit())
            .status();
        let mut stdout = io::stdout();
        let _ = stdout.write_all(b"\x1b[?25h");
        let _ = stdout.flush();
    }
}

fn parse_key_event(buf: &[u8]) -> KeyEvent {
    match buf {
        b"\x1b[A" | b"\x1bOA" | b"k" => KeyEvent::Up,
        b"\x1b[B" | b"\x1bOB" | b"j" => KeyEvent::Down,
        b"\r" | b"\n" => KeyEvent::Enter,
        b"\x1b" | [0x03] | b"q" => KeyEvent::Cancel,
        _ => KeyEvent::Other,
    }
}

fn step_index(current: usize, len: usize, delta: isize) -> usize {
    if len == 0 {
        return 0;
    }
    let len_isize = len as isize;
    (current as isize + delta).rem_euclid(len_isize) as usize
}

fn render_options<T>(stdout: &mut io::Stdout, options: &[SelectOption<T>], selected: usize) {
    for (idx, opt) in options.iter().enumerate() {
        let _ = write!(stdout, "\r\x1b[2K");
        if idx == selected {
            let _ = writeln!(stdout, "  \x1b[1;36m❯ {}\x1b[0m", opt.label);
        } else {
            let _ = writeln!(stdout, "    {}", opt.label);
        }
    }
    let _ = stdout.flush();
}

pub fn select_one<T: Clone>(
    prompt: &str,
    options: &[SelectOption<T>],
    default_idx: usize,
) -> Result<T, PwrctlError> {
    if options.is_empty() {
        return Err(PwrctlError::Validation(
            "select_one called with empty options".to_string(),
        ));
    }
    let mut selected = default_idx.min(options.len() - 1);
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Ok(options[selected].value.clone());
    }

    let guard = RawTerminalGuard::enter()?;
    let mut stdout = io::stdout();
    let _ = writeln!(
        stdout,
        "\x1b[1;36m?\x1b[0m {prompt} \x1b[2m(↑/↓, Enter)\x1b[0m"
    );
    render_options(&mut stdout, options, selected);

    let mut stdin = io::stdin();
    let mut buf = [0u8; 8];
    loop {
        let n = stdin.read(&mut buf).map_err(|source| PwrctlError::Io {
            path: std::path::PathBuf::from("/dev/stdin"),
            source,
        })?;
        if n == 0 {
            drop(guard);
            return Err(PwrctlError::Validation(
                "unexpected EOF on stdin".to_string(),
            ));
        }
        match parse_key_event(&buf[..n]) {
            KeyEvent::Up => {
                selected = step_index(selected, options.len(), -1);
                let _ = write!(stdout, "\x1b[{}A", options.len());
                render_options(&mut stdout, options, selected);
            }
            KeyEvent::Down => {
                selected = step_index(selected, options.len(), 1);
                let _ = write!(stdout, "\x1b[{}A", options.len());
                render_options(&mut stdout, options, selected);
            }
            KeyEvent::Enter => {
                let _ = write!(stdout, "\x1b[{}A\r\x1b[J", options.len() + 1);
                let _ = writeln!(
                    stdout,
                    "\x1b[1;32m✔\x1b[0m {prompt}: \x1b[1m{}\x1b[0m",
                    options[selected].label
                );
                let _ = stdout.flush();
                drop(guard);
                return Ok(options[selected].value.clone());
            }
            KeyEvent::Cancel => {
                let _ = write!(stdout, "\x1b[{}A\r\x1b[J", options.len() + 1);
                let _ = writeln!(stdout, "\x1b[1;33m✖\x1b[0m {prompt}: cancelled");
                let _ = stdout.flush();
                drop(guard);
                return Err(PwrctlError::Validation("cancelled by user".to_string()));
            }
            KeyEvent::Other => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_key_event_recognizes_arrows_enter_and_cancel() {
        assert_eq!(parse_key_event(b"\x1b[A"), KeyEvent::Up);
        assert_eq!(parse_key_event(b"\x1bOA"), KeyEvent::Up);
        assert_eq!(parse_key_event(b"k"), KeyEvent::Up);
        assert_eq!(parse_key_event(b"\x1b[B"), KeyEvent::Down);
        assert_eq!(parse_key_event(b"\x1bOB"), KeyEvent::Down);
        assert_eq!(parse_key_event(b"j"), KeyEvent::Down);
        assert_eq!(parse_key_event(b"\r"), KeyEvent::Enter);
        assert_eq!(parse_key_event(b"\n"), KeyEvent::Enter);
        assert_eq!(parse_key_event(b"\x1b"), KeyEvent::Cancel);
        assert_eq!(parse_key_event(&[0x03]), KeyEvent::Cancel);
        assert_eq!(parse_key_event(b"q"), KeyEvent::Cancel);
        assert_eq!(parse_key_event(b"x"), KeyEvent::Other);
    }

    #[test]
    fn step_index_wraps_around_bounds() {
        assert_eq!(step_index(0, 3, -1), 2);
        assert_eq!(step_index(2, 3, 1), 0);
        assert_eq!(step_index(1, 3, 1), 2);
        assert_eq!(step_index(0, 0, 1), 0);
    }
}

//! How big one character cell is, asked when a window opens.
//!
//! Covers are drawn as text, two pixels to a cell. To keep a square sleeve
//! square, their size has to follow the shape of a cell: `ESC [ 16 t` answers
//! with it in pixels. `ESC [ c` goes along because every terminal answers it.

pub(crate) mod art;

use std::io::Write;
#[cfg(not(windows))]
use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use crossterm::event;
use crossterm::event::{Event, KeyCode};
#[cfg(not(windows))]
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

#[cfg(windows)]
use crate::terminal::console;

/// How long to wait for a terminal that may never answer. Paid once, before the
/// UI is up, and only by terminals that stay silent.
const BUDGET: Duration = Duration::from_millis(250);

/// Assumed cell size when a terminal will not report one.
const ASSUMED_CELL: (u16, u16) = (8, 16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Graphics {
    /// Pixel size of one character cell, as `(width, height)`.
    pub cell: (u16, u16),
}

impl Graphics {
    /// What every failure path returns.
    pub fn blocks() -> Self {
        Self { cell: ASSUMED_CELL }
    }
}

/// Asks the terminal for the size of a cell.
pub fn detect() -> Graphics {
    Graphics { cell: parse(&ask().unwrap_or_default()).unwrap_or(ASSUMED_CELL) }
}

/// Writes both queries and collects whatever comes back within [`BUDGET`].
///
/// Raw mode is required: cooked input would hold the reply until a newline that
/// is never coming. Returns `None` when stdout is not a terminal at all.
#[cfg(not(windows))]
fn ask() -> Option<String> {
    if !io::stdout().is_terminal() {
        return None;
    }
    enable_raw_mode().ok()?;
    let reply = collect();
    let _ = disable_raw_mode();
    reply
}

#[cfg(windows)]
fn ask() -> Option<String> {
    let mut out = console::output().ok()?;
    let mut input = console::Input::open().ok()?;
    out.write_all(b"\x1b[c\x1b[16t").ok()?;
    out.flush().ok()?;

    let deadline = Instant::now() + BUDGET;
    let mut reply = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let Some(event) = input.next(left).ok()? else {
            if console::closed() { break; }
            continue;
        };
        collect_key(event, &mut reply);
        if complete(&reply) {
            break;
        }
    }
    if let Some(cell) = parse(&reply) { console::set_protocol_cell_size(cell); }
    (!reply.is_empty()).then_some(reply)
}

#[cfg(not(windows))]
fn collect() -> Option<String> {
    let mut out = io::stdout();
    out.write_all(b"\x1b[c\x1b[16t").ok()?;
    out.flush().ok()?;

    let deadline = Instant::now() + BUDGET;
    let mut reply = String::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !event::poll(left).unwrap_or(false) {
            break;
        }
        // Terminal replies arrive on the input stream as if typed. Presses
        // only: Windows reports releases too, which would double every
        // character of the reply.
        if let Ok(event) = event::read() {
            collect_key(event, &mut reply);
        }
        // Both replies are in: attributes end at `c`, the cell report at `t`.
        if complete(&reply) {
            break;
        }
    }

    (!reply.is_empty()).then_some(reply)
}

fn collect_key(event: Event, reply: &mut String) {
    // Terminal replies arrive as input records. Presses only: Windows also
    // reports releases, which would double every character of the reply.
    if let Event::Key(key) = event
        && key.is_press()
    {
        match key.code {
            KeyCode::Esc => reply.push('\x1b'),
            KeyCode::Char('\x1b') => reply.push('\x1b'),
            KeyCode::Char(c) => reply.push(c),
            _ => {}
        }
    }
}

fn complete(reply: &str) -> bool {
    reply.contains('c') && reply.contains('t')
}

/// Pulls the cell size out of the raw reply, wherever in it the answer is.
fn parse(reply: &str) -> Option<(u16, u16)> {
    // `ESC [ 6 ; <height> ; <width> t`, height first.
    let report = after(reply, "\x1b[6;")?.split('t').next()?;
    let mut parts = report.split(';');
    let height: u16 = parts.next()?.parse().ok()?;
    let width: u16 = parts.next()?.parse().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

fn after<'a>(haystack: &'a str, needle: &str) -> Option<&'a str> {
    haystack.split_once(needle).map(|(_, rest)| rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_cell_size_in_either_order() {
        assert_eq!(parse("\x1b[?61;4;6;7;14;21;22c\x1b[6;20;10t"), Some((10, 20)));
        assert_eq!(parse("\x1b[6;16;8t\x1b[?62;4;22c"), Some((8, 16)));
    }

    #[test]
    fn missing_partial_or_zero_replies_are_no_answer() {
        for reply in ["", "\x1b[?62;4c", "\x1b[6;20t", "\x1b[6;;t", "\x1b[6;0;0t"] {
            assert_eq!(parse(reply), None, "{reply:?}");
        }
    }
}

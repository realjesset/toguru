//! Arrow-key menus and questions.

use std::fmt::Write as _;
use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, read};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, size};

use super::{ansi, ink, mark};
use crate::error::{Error, Result};
use crate::placement::Prompter;

/// Keystrokes this close together search for one word.
const TYPING: Duration = Duration::from_millis(700);

/// True when both ends are a terminal that can redraw a menu, so a prompt can be answered.
pub fn can_prompt() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && ansi()
}

/// Fail fast instead of waiting for an answer nobody can give.
fn require_terminal(need: &str) -> Result<()> {
    if can_prompt() {
        return Ok(());
    }
    Err(Error::hint(
        format!("Missing {need}, and there's no interactive terminal to ask for it."),
        "Pass it as an argument instead (see --help).",
    ))
}

fn terminal_error(error: std::io::Error) -> Error {
    Error::new(format!("The terminal went away: {error}"))
}

/// Shorten a line to `width` columns without cutting through colour codes. A
/// wrapped line would throw off redrawing.
fn clip(line: &str, width: usize) -> String {
    let mut out = String::with_capacity(line.len());
    let (mut column, mut escape, mut coloured) = (0, false, false);
    for c in line.chars() {
        if escape {
            out.push(c);
            escape = c != 'm';
        } else if c == '\x1b' {
            (escape, coloured) = (true, true);
            out.push(c);
        } else if column + 1 < width {
            out.push(c);
            column += 1;
        }
    }
    if coloured {
        out.push_str("\x1b[0m");
    }
    out
}

/// How many terminal rows a line takes when it wraps at `width` columns.
fn rows_of(line: &str, width: usize) -> usize {
    let (mut columns, mut escape) = (0usize, false);
    for c in line.chars() {
        if escape {
            escape = c != 'm';
        } else if c == '\x1b' {
            escape = true;
        } else {
            columns += 1;
        }
    }
    columns.max(1).div_ceil(width)
}

fn terminal_width() -> usize {
    size().map_or(80, |(columns, _)| usize::from(columns)).max(20)
}

/// The terminal in raw mode, with a block of lines that is redrawn in place.
struct Screen {
    /// Rows from the top of the block to the cursor.
    cursor: usize,
}

impl Screen {
    fn open() -> Result<Self> {
        enable_raw_mode().map_err(terminal_error)?;
        Ok(Self { cursor: 0 })
    }

    /// Redraw a menu: one row per line, no cursor.
    fn draw_menu(&mut self, lines: &[String]) -> Result<()> {
        let width = terminal_width();
        let clipped: Vec<_> = lines.iter().map(|line| clip(line, width)).collect();
        let frame = format!("{}\x1b[?25l{}", self.rewind(), clipped.join("\r\n"));
        self.cursor = clipped.len().saturating_sub(1);
        self.print(&frame)
    }

    /// Redraw a question with a note under it, leaving the cursor after the
    /// question. Long ones wrap: their end is where the answer goes.
    fn draw_question(&mut self, question: &str, note: Option<&str>) -> Result<()> {
        let width = terminal_width();
        let mut frame = format!("{}\x1b[?25h{question}", self.rewind());
        self.cursor = rows_of(question, width) - 1;
        if let Some(note) = note {
            let up = self.cursor + rows_of(note, width);
            let _ = write!(frame, "\r\n{note}\x1b[{up}A\r{question}");
        }
        self.print(&frame)
    }

    /// Codes that return to the top of the block and clear it.
    fn rewind(&self) -> String {
        match self.cursor {
            0 => "\r\x1b[J".into(),
            rows => format!("\r\x1b[{rows}A\x1b[J"),
        }
    }

    fn print(&self, text: &str) -> Result<()> {
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush()).map_err(terminal_error)
    }

    /// Replace the block with the question and its answer.
    fn finish(self, message: &str, answer: &str) -> Result<()> {
        let line = format!("{} {} {}", ink::green(mark::FLOWER), ink::bold(message), ink::pink(answer));
        self.print(&format!("{}{line}\r\n", self.rewind()))
    }

    /// The next key press. Ctrl-C and Ctrl-D end the prompt.
    fn key(&self) -> Result<Option<KeyEvent>> {
        match read().map_err(terminal_error)? {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let control = key.modifiers.contains(KeyModifiers::CONTROL);
                if control && matches!(key.code, KeyCode::Char('c' | 'd')) {
                    self.print("\r\n")?;
                    return Err(Error::Cancelled);
                }
                Ok(Some(key))
            }
            _ => Ok(None),
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.print("\x1b[?25h");
        let _ = disable_raw_mode();
    }
}

/* --- menus --- */

pub enum Row<T> {
    /// A heading or spacer.
    Text(String),
    Choice(Choice<T>),
}

pub struct Choice<T> {
    /// What the menu shows.
    pub name: String,
    /// What it's called once picked; also what typing jumps to.
    pub short: String,
    pub value: T,
    /// Shown under the menu while highlighted.
    pub description: String,
    /// Why it can't be picked, if so.
    pub disabled: Option<&'static str>,
}

impl<T> Row<T> {
    pub fn new(name: String, short: &str, value: T) -> Self {
        Self::Choice(Choice { name, short: short.to_owned(), value, description: String::new(), disabled: None })
    }

    pub fn described(self, text: String) -> Self {
        match self {
            Self::Choice(choice) => Self::Choice(Choice { description: text, ..choice }),
            text => text,
        }
    }

    pub fn disabled(self, why: Option<&'static str>) -> Self {
        match self {
            Self::Choice(choice) => Self::Choice(Choice { disabled: why, ..choice }),
            text => text,
        }
    }

    fn open(&self) -> Option<&Choice<T>> {
        match self {
            Self::Choice(choice) if choice.disabled.is_none() => Some(choice),
            _ => None,
        }
    }
}

/// The first line of the visible part of a menu, keeping `cursor` in view.
fn scroll(cursor: usize, rows: usize, page: usize) -> usize {
    cursor.saturating_sub(page / 2).min(rows.saturating_sub(page))
}

/// Arrow-key picker. `need` names what's asked for when there's no terminal.
pub fn choose<T>(message: &str, need: &str, mut rows: Vec<Row<T>>) -> Result<T> {
    require_terminal(need)?;
    let open: Vec<usize> = (0..rows.len()).filter(|&at| rows[at].open().is_some()).collect();
    if open.is_empty() {
        return Err(Error::new("Nothing to pick from."));
    }
    let mut at = 0;
    let mut typed = (String::new(), Instant::now());
    let mut screen = Screen::open()?;
    loop {
        let cursor = open[at];
        let height = size().map_or(24, |(_, lines)| usize::from(lines));
        let page = height.saturating_sub(6).clamp(3, 20);
        let top = scroll(cursor, rows.len(), page);
        let mut lines = vec![format!("{} {}", ink::pink(mark::PETAL), ink::bold(message))];
        lines.extend(rows.iter().enumerate().skip(top).take(page).map(|(index, row)| match row {
            Row::Text(text) => format!(" {text}"),
            Row::Choice(Choice { name, disabled: Some(why), .. }) => ink::muted(&format!("  {name} {why}")),
            Row::Choice(choice) if index == cursor => format!("{} {}", ink::pink("❯"), choice.name),
            Row::Choice(choice) => format!("  {}", choice.name),
        }));
        lines.push(String::new());
        if let Some(choice) = rows[cursor].open().filter(|choice| !choice.description.is_empty()) {
            lines.push(format!("  {}", choice.description));
        }
        lines.push(ink::muted("↑↓ move  ·  ⏎ pick"));
        screen.draw_menu(&lines)?;

        let Some(key) = screen.key()? else { continue };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Up => at = at.checked_sub(1).unwrap_or(open.len() - 1),
            KeyCode::Char('p') if control => at = at.checked_sub(1).unwrap_or(open.len() - 1),
            KeyCode::Down => at = (at + 1) % open.len(),
            KeyCode::Char('n') if control => at = (at + 1) % open.len(),
            KeyCode::Home => at = 0,
            KeyCode::End => at = open.len() - 1,
            KeyCode::Enter => {
                let Row::Choice(choice) = rows.swap_remove(cursor) else { continue };
                screen.finish(message, &choice.short)?;
                return Ok(choice.value);
            }
            KeyCode::Char(c) if !control => {
                if typed.1.elapsed() > TYPING {
                    typed.0.clear();
                }
                typed.0.extend(c.to_lowercase());
                typed.1 = Instant::now();
                let matches =
                    |row: &Row<T>| row.open().is_some_and(|choice| choice.short.to_lowercase().starts_with(&typed.0));
                if let Some(found) = open.iter().position(|&index| matches(&rows[index])) {
                    at = found;
                }
            }
            _ => {}
        }
    }
}

/* --- questions --- */

/// Ask for a line of text. The answer is trimmed.
pub fn ask(
    message: &str,
    need: &str,
    default: Option<&str>,
    check: &dyn Fn(&str) -> Result<(), String>,
) -> Result<String> {
    require_terminal(need)?;
    let mut answer = String::new();
    let mut problem = None;
    let mut screen = Screen::open()?;
    loop {
        let offer = default.filter(|_| answer.is_empty()).map(|text| ink::muted(&format!("({text}) ")));
        let prefix = format!("{} {} {}", ink::pink(mark::PETAL), ink::bold(message), offer.unwrap_or_default());
        let note = problem.as_ref().map(|text: &String| ink::red(&format!("> {text}")));
        screen.draw_question(&format!("{prefix}{answer}"), note.as_deref())?;

        let Some(key) = screen.key()? else { continue };
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        problem = None;
        match key.code {
            KeyCode::Enter => {
                let value = if answer.trim().is_empty() { default.unwrap_or_default() } else { answer.trim() };
                match check(value) {
                    Ok(()) => {
                        let value = value.to_owned();
                        screen.finish(message, &value)?;
                        return Ok(value);
                    }
                    Err(text) => problem = Some(text),
                }
            }
            KeyCode::Tab if answer.is_empty() => answer.push_str(default.unwrap_or_default()),
            KeyCode::Backspace => {
                answer.pop();
            }
            KeyCode::Char('u' | 'w') if control => answer.clear(),
            KeyCode::Char(c) if !control => answer.push(c),
            _ => {}
        }
    }
}

/// Ask a yes/no question.
pub fn agree(message: &str, need: &str, default: bool) -> Result<bool> {
    require_terminal(need)?;
    let options = ink::muted(if default { "(Y/n)" } else { "(y/N)" });
    let mut screen = Screen::open()?;
    screen.draw_question(&format!("{} {} {options} ", ink::pink(mark::PETAL), ink::bold(message)), None)?;
    loop {
        let answer = match screen.key()?.map(|key| key.code) {
            Some(KeyCode::Enter) => default,
            Some(KeyCode::Char('y' | 'Y')) => true,
            Some(KeyCode::Char('n' | 'N')) => false,
            _ => continue,
        };
        screen.finish(message, if answer { "yes" } else { "no" })?;
        return Ok(answer);
    }
}

/// Asks on the terminal, or takes the defaults when there is none.
pub struct Terminal {
    interactive: bool,
}

impl Terminal {
    pub fn new() -> Self {
        Self { interactive: can_prompt() }
    }
}

impl Prompter for Terminal {
    fn interactive(&self) -> bool {
        self.interactive
    }

    fn ask_name(
        &mut self,
        message: &str,
        suggested: &str,
        check: &dyn Fn(&str) -> Result<(), String>,
    ) -> Result<String> {
        ask(message, "a profile name", Some(suggested), check)
    }

    fn confirm(&mut self, message: &str, fallback: bool) -> Result<bool> {
        agree(message, "confirmation", fallback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_counts_columns_not_colour_codes() {
        assert_eq!(clip("héllo", 80), "héllo");
        assert_eq!(clip("hello world", 6), "hello");
        assert_eq!(clip("\x1b[38;5;1mhello\x1b[39m world", 4), "\x1b[38;5;1mhel\x1b[39m\x1b[0m");
    }

    #[test]
    fn wrapped_rows_ignore_colour_codes() {
        let rows = |text| rows_of(text, 5);
        assert_eq!((rows(""), rows("hello"), rows("hello!")), (1, 1, 2));
        assert_eq!(rows("\x1b[38;5;218mhello\x1b[39m"), 1);
    }

    #[test]
    fn the_cursor_stays_in_view() {
        for cursor in 0..50 {
            let top = scroll(cursor, 50, 7);
            assert!((top..top + 7).contains(&cursor) && top + 7 <= 50);
        }
        assert_eq!(scroll(2, 3, 20), 0);
    }
}

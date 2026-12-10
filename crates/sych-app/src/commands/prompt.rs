//! Questions on a terminal: asked on stderr, answered on stdin.

use std::io::{self, BufRead, IsTerminal, Write};

/// Whether a question can be shown and answered: stdin and stderr are both terminals.
pub fn interactive() -> bool {
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

/// Shows `question` and reads one line, trimmed; `None` when it cannot be shown or read.
pub fn line(question: &str) -> Option<String> {
    let mut err = io::stderr();
    write!(err, "{question}").and_then(|()| err.flush()).ok()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer).ok()?;
    Some(answer.trim().to_owned())
}

/// A `[y/N]` question: only `y` or `yes` is a yes.
pub fn confirm(question: &str) -> bool {
    line(&format!("{question} [y/N] "))
        .is_some_and(|a| matches!(a.to_ascii_lowercase().as_str(), "y" | "yes"))
}

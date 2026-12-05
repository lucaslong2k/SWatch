use std::io::{self, Write};

use super::cli_exit_codes::CliError;

pub fn ask_yes_no(question: &str) -> bool {
    eprint!("{question} [y/N]: ");
    let _ = io::stderr().flush();
    let mut answer = String::new();
    let _ = io::stdin().read_line(&mut answer);
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

pub fn require_confirmation(
    assume_yes: bool,
    stdin_is_tty: bool,
    question: &str,
) -> Result<(), CliError> {
    if assume_yes {
        return Ok(());
    }
    if !stdin_is_tty {
        return Err(CliError::needs_confirm(format!(
            "{question} — cần xác nhận nhưng không có TTY. Thêm cờ --yes để xác nhận không tương tác."
        )));
    }
    if ask_yes_no(question) {
        Ok(())
    } else {
        Err(CliError::needs_confirm("Đã hủy thao tác."))
    }
}

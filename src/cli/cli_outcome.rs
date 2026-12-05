use super::cli_exit_codes::EXIT_OK;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutput {
    pub stdout: String,
    pub exit_code: i32,
}

impl CliOutput {
    pub fn ok(stdout: String) -> Self {
        Self {
            stdout,
            exit_code: EXIT_OK,
        }
    }

    pub fn with_exit_code(stdout: String, exit_code: i32) -> Self {
        Self { stdout, exit_code }
    }
}

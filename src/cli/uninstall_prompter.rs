use super::cli_confirm::ask_yes_no;

pub trait UninstallPrompter {
    fn confirm(&mut self, question: &str) -> bool;
}

pub struct StdinPrompter;

impl UninstallPrompter for StdinPrompter {
    fn confirm(&mut self, question: &str) -> bool {
        ask_yes_no(question)
    }
}

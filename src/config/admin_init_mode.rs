use std::io::IsTerminal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminInitMode {
    InteractiveTty,
    HeadlessLocked,
}

impl AdminInitMode {
    pub fn detect(machine_readable_output: bool) -> Self {
        if !machine_readable_output && std::io::stdout().is_terminal() {
            Self::InteractiveTty
        } else {
            Self::HeadlessLocked
        }
    }

    pub fn must_change_password(self) -> bool {
        self == Self::InteractiveTty
    }

    pub fn password_locked(self) -> bool {
        self == Self::HeadlessLocked
    }
}

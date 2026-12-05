use std::time::Duration;

use crate::utils::command_runner::run_command_status_sync;

use super::install_manifest::resolve_lifecycle_root;

const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(20);

pub struct SystemctlControl {
    sandboxed: bool,
}

impl SystemctlControl {
    pub fn new(sandboxed: bool) -> Self {
        Self { sandboxed }
    }

    pub fn detect() -> Self {
        Self::new(resolve_lifecycle_root().is_some())
    }

    fn run(&self, args: &[&str]) -> bool {
        if self.sandboxed {
            return true;
        }
        let mut full = vec!["--no-ask-password"];
        full.extend_from_slice(args);
        run_command_status_sync("systemctl", &full, SYSTEMCTL_TIMEOUT)
    }

    pub fn daemon_reload(&self) -> bool {
        self.run(&["daemon-reload"])
    }

    fn run_units(&self, verb: &str, units: &[&str]) -> bool {
        let mut args = vec![verb];
        args.extend_from_slice(units);
        self.run(&args)
    }

    pub fn enable(&self, units: &[&str]) -> bool {
        self.run_units("enable", units)
    }

    pub fn disable(&self, units: &[&str]) -> bool {
        self.run_units("disable", units)
    }

    pub fn start(&self, units: &[&str]) -> bool {
        self.run_units("start", units)
    }

    pub fn restart(&self, units: &[&str]) -> bool {
        self.run_units("restart", units)
    }

    pub fn stop(&self, units: &[&str]) -> bool {
        self.run_units("stop", units)
    }

    pub fn reset_failed(&self, unit: &str) -> bool {
        self.run(&["reset-failed", unit])
    }

    pub fn is_active(&self, unit: &str) -> bool {
        !self.sandboxed && self.run(&["is-active", "--quiet", unit])
    }
}

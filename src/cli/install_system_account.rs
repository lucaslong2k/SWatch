use std::io;
use std::path::Path;
use std::time::Duration;

use crate::utils::command_runner::run_command_status_sync;

use super::cli_exit_codes::CliError;
use super::install_manifest::{SERVICE_USER, resolve_lifecycle_root};
use super::install_undo_stack::UndoStack;

const ACCOUNT_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const CHOWN_TIMEOUT: Duration = Duration::from_secs(120);
const NOLOGIN_SHELL: &str = "/usr/sbin/nologin";
const FALLBACK_SHELL: &str = "/bin/false";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountOutcome {
    pub user_created: bool,
    pub group_created: bool,
}

pub struct SystemAccount {
    sandboxed: bool,
}

fn command_ok(bin: &str, args: &[&str]) -> bool {
    run_command_status_sync(bin, args, ACCOUNT_COMMAND_TIMEOUT)
}

fn as_io_result(ok: bool, what: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(format!("{what} thất bại")))
    }
}

impl SystemAccount {
    pub fn new(sandboxed: bool) -> Self {
        Self { sandboxed }
    }

    pub fn detect() -> Self {
        Self::new(resolve_lifecycle_root().is_some())
    }

    fn group_exists(&self) -> bool {
        !self.sandboxed && command_ok("getent", &["group", SERVICE_USER])
    }

    fn user_exists(&self) -> bool {
        !self.sandboxed && command_ok("id", &[SERVICE_USER])
    }

    pub fn ensure(
        &self,
        data_dir: &Path,
        undo: &mut UndoStack,
    ) -> Result<AccountOutcome, CliError> {
        let mut outcome = AccountOutcome::default();
        if !self.group_exists() {
            if !self.sandboxed {
                as_io_result(
                    command_ok("groupadd", &["--system", SERVICE_USER]),
                    "Tạo nhóm hệ thống swatch",
                )?;
                undo.push("xóa nhóm swatch", || {
                    as_io_result(command_ok("groupdel", &[SERVICE_USER]), "Xóa nhóm swatch")
                });
            }
            outcome.group_created = true;
        }
        if !self.user_exists() {
            if !self.sandboxed {
                let shell = if Path::new(NOLOGIN_SHELL).exists() {
                    NOLOGIN_SHELL
                } else {
                    FALLBACK_SHELL
                };
                let home = data_dir.to_string_lossy().into_owned();
                as_io_result(
                    command_ok(
                        "useradd",
                        &[
                            "--system",
                            "--gid",
                            SERVICE_USER,
                            "--home-dir",
                            &home,
                            "--no-create-home",
                            "--shell",
                            shell,
                            SERVICE_USER,
                        ],
                    ),
                    "Tạo tài khoản hệ thống swatch",
                )?;
                undo.push("xóa tài khoản swatch", || {
                    as_io_result(
                        command_ok("userdel", &[SERVICE_USER]),
                        "Xóa tài khoản swatch",
                    )
                });
            }
            outcome.user_created = true;
        }
        Ok(outcome)
    }

    pub fn chown_tree(&self, dir: &Path) -> bool {
        if self.sandboxed {
            return true;
        }
        let owner = format!("{SERVICE_USER}:{SERVICE_USER}");
        run_command_status_sync(
            "chown",
            &["-R", &owner, &dir.to_string_lossy()],
            CHOWN_TIMEOUT,
        )
    }

    pub fn remove(&self, remove_user: bool, remove_group: bool) -> Vec<String> {
        let mut removed = Vec::new();
        if remove_user
            && (self.sandboxed || (self.user_exists() && command_ok("userdel", &[SERVICE_USER])))
        {
            removed.push(format!("user:{SERVICE_USER}"));
        }
        if remove_group
            && (self.sandboxed || (self.group_exists() && command_ok("groupdel", &[SERVICE_USER])))
        {
            removed.push(format!("group:{SERVICE_USER}"));
        }
        removed
    }
}

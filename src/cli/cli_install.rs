use std::path::PathBuf;
use std::time::Duration;

use crate::config::admin_init_mode::AdminInitMode;

use super::cli_command::{CliInvocation, InstallOptions};
use super::cli_doctor::{CheckStatus, DoctorCheck, DoctorContext, build_report};
use super::cli_doctor_checks::check_ca_certificates;
use super::cli_exit_codes::CliError;
use super::cli_outcome::CliOutput;
use super::cli_runner::detect_lan_ipv4;
use super::install_binary_installer::BinaryInstaller;
use super::install_bootstrap_verifier::verify_bootstrap;
use super::install_database_initializer::{
    DatabaseInitOutcome, DatabaseInitRequest, initialize_database,
};
use super::install_logger::{InstallLogger, StepLevel};
use super::install_manifest::{
    DEFAULT_SYSTEM_DATA_DIR, InstallManifest, ManifestPaths, manifest_path_for, map_system_path,
    resolve_lifecycle_root,
};
use super::install_package_installer::{PackageInstaller, PackageManager};
use super::install_plan::InstallPlan;
use super::install_port_picker::pick_install_port;
use super::install_service_unit_writer::{APPLY_PATH_UNIT_NAME, SERVICE_UNIT_NAME, ServiceUnitSet};
use super::install_summary::{AdminSummary, InstallReport};
use super::install_system_account::SystemAccount;
use super::install_system_deps_log::{append_system_dep, locate_system_deps_file};
use super::install_undo_stack::UndoStack;
use super::lifecycle_systemctl::SystemctlControl;
use super::single_instance_guard::{
    FileLockGuard, acquire_lifecycle_lock, is_daemon_lock_held, lifecycle_lock_path,
};
use crate::utils::path_remover::remove_path_if_exists;

const SERVICE_ACTIVE_POLLS: u32 = 80;
const SERVICE_ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(500);
const DATA_SUBDIRS: [&str; 2] = ["staged", "backups"];

pub struct InstallRequest {
    pub options: InstallOptions,
    pub data_dir: PathBuf,
    pub source_binary: PathBuf,
    pub admin_mode: AdminInitMode,
    pub dry_run: bool,
    pub json: bool,
}

impl InstallRequest {
    pub fn from_invocation(
        inv: &CliInvocation,
        options: &InstallOptions,
    ) -> Result<Self, CliError> {
        Ok(Self {
            data_dir: options
                .data_dir
                .clone()
                .unwrap_or_else(|| map_system_path(DEFAULT_SYSTEM_DATA_DIR)),
            options: options.clone(),
            source_binary: std::env::current_exe()?,
            admin_mode: AdminInitMode::detect(inv.json),
            dry_run: inv.dry_run,
            json: inv.json,
        })
    }
}

struct InstallContext {
    paths: ManifestPaths,
    existing: Option<InstallManifest>,
    sandboxed: bool,
}

fn is_tolerated_failure(check: &DoctorCheck, sandboxed: bool, skip_deps: bool) -> bool {
    check.id == "http_port"
        || (!skip_deps && check.id == "ca_certificates")
        || (sandboxed && matches!(check.id, "root" | "systemd"))
}

fn run_preflight(req: &InstallRequest, ctx: &InstallContext) -> Result<(), CliError> {
    let euid = if ctx.sandboxed {
        0
    } else {
        unsafe { libc::geteuid() }
    };
    let report = build_report(&DoctorContext {
        data_dir: req.data_dir.clone(),
        preflight: true,
        euid,
    });
    let blocking: Vec<String> = report
        .checks
        .iter()
        .filter(|c| {
            c.status == CheckStatus::Fail
                && !is_tolerated_failure(c, ctx.sandboxed, req.options.skip_deps)
        })
        .map(|c| match &c.remediation {
            Some(fix) => format!("[FAIL] {} — {}\n       khắc phục: {fix}", c.id, c.message),
            None => format!("[FAIL] {} — {}", c.id, c.message),
        })
        .collect();
    if blocking.is_empty() {
        return Ok(());
    }
    Err(CliError::general(format!(
        "Kiểm tra tiền cài đặt (preflight) không đạt, chưa ghi bất kỳ tệp hệ thống nào:\n{}",
        blocking.join("\n")
    )))
}

fn resolve_port(req: &InstallRequest, ctx: &InstallContext) -> Result<u16, CliError> {
    let previous = ctx.existing.as_ref().map(|m| m.server_port);
    if req.options.port.is_none()
        && let Some(port) = previous
        && is_daemon_lock_held(&req.data_dir)
    {
        return Ok(port);
    }
    pick_install_port(req.options.port, previous)
}

pub async fn run_install_command(req: InstallRequest) -> Result<CliOutput, CliError> {
    if let Some((sums, sig)) = &req.options.verify_bootstrap {
        verify_bootstrap(sums, sig, &req.source_binary)?;
    }
    let mut ctx = InstallContext {
        paths: ManifestPaths::system_defaults(&req.data_dir),
        existing: None,
        sandboxed: resolve_lifecycle_root().is_some(),
    };
    run_preflight(&req, &ctx)?;
    ctx.existing = InstallManifest::load_or_none(&req.data_dir)?;
    let port = resolve_port(&req, &ctx)?;
    if req.dry_run {
        let plan = InstallPlan::build(&req.options, port, &req.data_dir, &ctx.paths);
        return Ok(CliOutput::ok(if req.json {
            plan.render_json()?
        } else {
            plan.render_text()
        }));
    }
    let mut undo = UndoStack::new();
    let lock_path = lifecycle_lock_path(&req.data_dir);
    let lock_parent = lock_path.parent().map(PathBuf::from);
    let lock_parent_existed = lock_parent.as_ref().is_some_and(|p| p.exists());
    let lock_existed = lock_path.exists();
    if let Some(parent) = &lock_parent {
        std::fs::create_dir_all(parent)?;
    }
    let lock = match acquire_lifecycle_lock(&req.data_dir) {
        Ok(guard) => guard,
        Err(err) => {
            if !lock_existed {
                let _ = std::fs::remove_file(&lock_path);
            }
            if !lock_parent_existed && let Some(parent) = &lock_parent {
                let _ = std::fs::remove_dir(parent);
            }
            return Err(err);
        }
    };
    if !lock_existed || !lock_parent_existed {
        let lp = (!lock_existed).then(|| lock_path.clone());
        let parent_rm = (!lock_parent_existed).then_some(lock_parent).flatten();
        undo.push(
            format!("dọn khóa vòng đời {}", lock_path.display()),
            move || {
                if let Some(p) = &lp {
                    let _ = std::fs::remove_file(p);
                }
                if let Some(dir) = &parent_rm {
                    let _ = std::fs::remove_dir(dir);
                }
                Ok(())
            },
        );
    }
    let logger = match InstallLogger::open(&ctx.paths.log_dir, !req.json) {
        Ok(log) => log,
        Err(err) => {
            drop(lock);
            undo.rollback();
            return Err(err);
        }
    };
    let mut run = InstallRun::new(&req, ctx, port, logger, undo, lock, lock_path);
    match run.execute().await {
        Ok(report) => Ok(CliOutput::ok(if req.json {
            report.render_json()?
        } else {
            report.render_text()
        })),
        Err(err) => Err(run.abort(err)),
    }
}

struct InstallRun<'a> {
    req: &'a InstallRequest,
    ctx: InstallContext,
    port: u16,
    undo: UndoStack,
    logger: InstallLogger,
    manifest: InstallManifest,
    systemctl: SystemctlControl,
    account: SystemAccount,
    lock: Option<FileLockGuard>,
    lock_path: PathBuf,
    extra_notes: Vec<String>,
}

impl<'a> InstallRun<'a> {
    fn new(
        req: &'a InstallRequest,
        ctx: InstallContext,
        port: u16,
        logger: InstallLogger,
        undo: UndoStack,
        lock: FileLockGuard,
        lock_path: PathBuf,
    ) -> Self {
        let mut manifest = ctx.existing.clone().unwrap_or_else(|| {
            InstallManifest::new(env!("CARGO_PKG_VERSION"), port, &req.data_dir)
        });
        manifest.installed_version = env!("CARGO_PKG_VERSION").to_string();
        manifest.server_port = port;
        manifest.paths = ctx.paths.clone();
        Self {
            req,
            ctx,
            port,
            undo,
            logger,
            manifest,
            systemctl: SystemctlControl::detect(),
            account: SystemAccount::detect(),
            lock: Some(lock),
            lock_path,
            extra_notes: Vec::new(),
        }
    }

    fn pass(&mut self, step: &str, message: &str) {
        self.logger.record(step, StepLevel::Pass, message);
    }

    fn fail(&mut self, step: &str, err: impl Into<CliError>) -> CliError {
        let err = err.into();
        self.logger.record(step, StepLevel::Fail, &err.message);
        err
    }

    fn abort(mut self, err: CliError) -> CliError {
        let outcomes = std::mem::take(&mut self.undo).rollback();
        for outcome in &outcomes {
            match &outcome.error {
                None => self
                    .logger
                    .record("rollback", StepLevel::Pass, &outcome.label),
                Some(e) => self.logger.record(
                    "rollback",
                    StepLevel::Warn,
                    &format!("{}: {e}", outcome.label),
                ),
            }
        }
        let note = format!(
            "{}\nĐã hoàn tác {} bước đã thực hiện. Nhật ký: {}",
            err.message,
            outcomes.len(),
            self.logger.path().display()
        );
        drop(self.lock.take());
        CliError {
            code: err.code,
            message: note,
        }
    }

    async fn execute(&mut self) -> Result<InstallReport, CliError> {
        self.pass("preflight", "Kiểm tra tiền cài đặt đạt");
        let lock_msg = format!("Đã giữ khóa vòng đời {}", self.lock_path.display());
        self.pass("lock", &lock_msg);
        self.install_packages()?;
        self.ensure_account()?;
        self.cleanup_legacy()?;
        self.prepare_directories()?;
        self.install_binary()?;
        let database = self.initialize_database().await?;
        self.write_units()?;
        self.save_manifest(&database)?;
        let started = self.activate_services().await?;
        self.pass("summary", "Cài đặt hoàn tất");
        Ok(self.build_report(&database, started))
    }

    fn install_packages(&mut self) -> Result<(), CliError> {
        let installer = PackageInstaller::detect();
        let missing = installer.missing();
        if self.req.options.skip_deps {
            if missing.is_empty() {
                self.pass("packages", "Bỏ qua cài gói phụ thuộc (--skip-deps)");
                return Ok(());
            }
            let manager = PackageManager::detect().unwrap_or(PackageManager::Apt);
            let commands: Vec<String> = missing
                .iter()
                .map(|pkg| format!("sudo {}", manager.command_line(pkg)))
                .collect();
            let hint = format!(
                "Thiếu gói phụ thuộc ({}) do bật --skip-deps. Hãy tự cài thủ công: {}",
                missing.join(", "),
                commands.join(" && ")
            );
            self.logger.record("packages", StepLevel::Warn, &hint);
            self.extra_notes.push(hint);
            return Ok(());
        }
        if missing.is_empty() {
            self.pass("packages", "Đủ gói tối thiểu, không cần cài thêm");
            return Ok(());
        }
        let deps_file = locate_system_deps_file(&self.req.data_dir, self.ctx.sandboxed);
        for package in missing {
            let (manager, command) = installer
                .install(package)
                .map_err(|e| self.fail("packages", e))?;
            self.manifest.record_package(manager.name(), package);
            append_system_dep(
                &deps_file,
                package,
                &command,
                "gói tối thiểu để SWatch chạy ổn định",
            )
            .map_err(|e| self.fail("packages", e))?;
            self.pass(
                "packages",
                &format!("Đã cài {package} bằng {}", manager.name()),
            );
        }
        if !self.ctx.sandboxed {
            let ca_check = check_ca_certificates(&DoctorContext {
                data_dir: self.req.data_dir.clone(),
                preflight: true,
                euid: unsafe { libc::geteuid() },
            });
            if ca_check.status == CheckStatus::Fail {
                return Err(self.fail(
                    "packages",
                    CliError::general(format!(
                        "{}: {}",
                        ca_check.message,
                        ca_check.remediation.unwrap_or_default()
                    )),
                ));
            }
        }
        Ok(())
    }

    fn ensure_account(&mut self) -> Result<(), CliError> {
        let outcome = self
            .account
            .ensure(&self.req.data_dir, &mut self.undo)
            .map_err(|e| self.fail("account", e))?;
        self.manifest.user_created_by_installer |= outcome.user_created;
        self.manifest.group_created_by_installer |= outcome.group_created;
        self.pass("account", "Tài khoản và nhóm hệ thống swatch sẵn sàng");
        Ok(())
    }

    fn cleanup_legacy(&mut self) -> Result<(), CliError> {
        if self.systemctl.is_active(SERVICE_UNIT_NAME) {
            self.systemctl
                .stop(&[SERVICE_UNIT_NAME, APPLY_PATH_UNIT_NAME]);
            self.undo.push("khởi động lại dịch vụ cũ", || {
                SystemctlControl::detect().start(&[SERVICE_UNIT_NAME]);
                Ok(())
            });
            self.pass("legacy", "Đã dừng dịch vụ đang chạy để nâng cấp");
        }
        for path in self.ctx.paths.legacy_cleanup_paths.clone() {
            if !path.exists() {
                continue;
            }
            self.undo
                .snapshot_file(&path)
                .and_then(|()| remove_path_if_exists(&path).map(|_| ()))
                .map_err(|e| self.fail("legacy", e))?;
            self.pass(
                "legacy",
                &format!("Đã gỡ cấu hình đặc quyền cũ {}", path.display()),
            );
        }
        Ok(())
    }

    fn prepare_directories(&mut self) -> Result<(), CliError> {
        let data_dir = self.req.data_dir.clone();
        let mut dirs = vec![data_dir.clone(), self.ctx.paths.log_dir.clone()];
        dirs.extend(DATA_SUBDIRS.iter().map(|name| data_dir.join(name)));
        for dir in dirs {
            self.undo
                .ensure_dir(&dir)
                .map_err(|e| self.fail("layout", e))?;
        }
        self.pass(
            "layout",
            &format!("Đã chuẩn bị thư mục {}", data_dir.display()),
        );
        Ok(())
    }

    fn install_binary(&mut self) -> Result<(), CliError> {
        let paths = self.ctx.paths.clone();
        let installer = BinaryInstaller::new(&paths);
        let action = installer
            .install(&self.req.source_binary, &mut self.undo)
            .map_err(|e| self.fail("binary", e))?;
        installer
            .link_short_name(&mut self.undo)
            .map_err(|e| self.fail("binary", e))?;
        self.pass(
            "binary",
            &format!("Tệp thực thi {:?}: {}", action, paths.binary_path.display()),
        );
        Ok(())
    }

    async fn initialize_database(&mut self) -> Result<DatabaseInitOutcome, CliError> {
        let data_dir = self.req.data_dir.clone();
        if is_daemon_lock_held(&data_dir) {
            return Err(self.fail(
                "database",
                CliError::lock_busy(
                    "Dịch vụ SWatch đang giữ khóa cơ sở dữ liệu (.swatch.daemon.lock); hãy dừng tiến trình đang chạy trước khi cài đặt.",
                ),
            ));
        }
        for name in ["swatch.db", "swatch.db-wal", "swatch.db-shm", "recordings"] {
            self.undo.track_if_absent(&data_dir.join(name));
        }
        if let Some(dir) = &self.req.options.recordings_dir {
            self.undo
                .ensure_dir(dir)
                .map_err(|e| self.fail("database", e))?;
            self.undo
                .track_if_absent(&dir.join(crate::config::app_config::VOLUME_META_FILENAME));
        }
        let outcome = initialize_database(&DatabaseInitRequest {
            data_dir: &data_dir,
            port: self.port,
            channel: &self.req.options.channel,
            recordings_dir: self.req.options.recordings_dir.as_deref(),
            admin_mode: self.req.admin_mode,
        })
        .await
        .map_err(|e| self.fail("database", e))?;
        if outcome.recordings_dir_ignored {
            self.logger.record(
                "database",
                StepLevel::Warn,
                "Bỏ qua --recordings-dir vì cơ sở dữ liệu đã tồn tại; dùng `sw storage add`",
            );
        }
        for dir in [&data_dir, &outcome.default_volume_path] {
            if !self.account.chown_tree(dir) {
                self.logger.record(
                    "database",
                    StepLevel::Warn,
                    &format!("Không đổi được chủ sở hữu {}", dir.display()),
                );
            }
        }
        self.pass(
            "database",
            &format!("Cơ sở dữ liệu sẵn sàng, cổng {}", self.port),
        );
        Ok(outcome)
    }

    fn write_units(&mut self) -> Result<(), CliError> {
        let units = ServiceUnitSet::new(&self.req.data_dir, self.port);
        let targets = self.ctx.paths.systemd_units.clone();
        let written = units
            .write_all(&targets, &mut self.undo)
            .map_err(|e| self.fail("units", e))?;
        self.pass("units", &format!("Đã ghi {} đơn vị systemd", written.len()));
        Ok(())
    }

    fn save_manifest(&mut self, database: &DatabaseInitOutcome) -> Result<(), CliError> {
        let log_path = self.logger.path().to_path_buf();
        if !self.manifest.install_logs.contains(&log_path) {
            self.manifest.install_logs.push(log_path);
        }
        self.manifest
            .register_storage_volume(&database.default_volume_path, true)
            .map_err(|e| self.fail("manifest", e))?;
        let manifest_path = manifest_path_for(&self.req.data_dir);
        self.undo
            .snapshot_file(&manifest_path)
            .map_err(|e| self.fail("manifest", e))?;
        self.manifest
            .save_atomic()
            .map_err(|e| self.fail("manifest", e))?;
        if !self.account.chown_tree(&self.req.data_dir) {
            self.logger.record(
                "manifest",
                StepLevel::Warn,
                "Không đổi được chủ sở hữu thư mục dữ liệu",
            );
        }
        self.pass("manifest", &format!("Đã ghi {}", manifest_path.display()));
        Ok(())
    }

    async fn activate_services(&mut self) -> Result<bool, CliError> {
        let units = [SERVICE_UNIT_NAME, APPLY_PATH_UNIT_NAME];
        if !self.systemctl.daemon_reload() {
            return Err(self.fail(
                "services",
                CliError::general("systemctl daemon-reload thất bại"),
            ));
        }
        self.undo.push("tắt dịch vụ vừa kích hoạt", move || {
            let ctl = SystemctlControl::detect();
            ctl.stop(&units);
            ctl.disable(&units);
            ctl.daemon_reload();
            Ok(())
        });
        if !self.systemctl.enable(&units) {
            return Err(self.fail("services", CliError::general("systemctl enable thất bại")));
        }
        if self.req.options.no_start || self.ctx.sandboxed {
            self.pass(
                "services",
                "Đã kích hoạt đơn vị systemd (không khởi động dịch vụ)",
            );
            return Ok(false);
        }
        if !self.systemctl.start(&units) {
            return Err(self.fail("services", CliError::general("systemctl start thất bại")));
        }
        for _ in 0..SERVICE_ACTIVE_POLLS {
            if self.systemctl.is_active(SERVICE_UNIT_NAME) {
                self.pass("services", "swatch.service đã active");
                return Ok(true);
            }
            tokio::time::sleep(SERVICE_ACTIVE_POLL_INTERVAL).await;
        }
        Err(self.fail(
            "services",
            CliError::general("swatch.service không báo active trong 40 giây; xem: sw logs -n 100"),
        ))
    }

    fn build_report(&self, database: &DatabaseInitOutcome, started: bool) -> InstallReport {
        let mut notes = if self.ctx.sandboxed {
            vec!["Chạy trong sandbox vòng đời: không gọi systemctl/apt/useradd thật.".to_string()]
        } else {
            Vec::new()
        };
        notes.extend(self.extra_notes.iter().cloned());
        InstallReport {
            version: self.manifest.installed_version.clone(),
            port: self.port,
            url: format!("http://{}:{}", detect_lan_ipv4(), self.port),
            data_dir: self.req.data_dir.display().to_string(),
            recordings_dir: database.default_volume_path.display().to_string(),
            binary_path: self.ctx.paths.binary_path.display().to_string(),
            systemd_units: self
                .ctx
                .paths
                .systemd_units
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            install_log: self.logger.path().display().to_string(),
            service_started: started,
            auto_installed_packages: self
                .manifest
                .auto_installed_packages
                .iter()
                .map(|p| p.package.clone())
                .collect(),
            admin: AdminSummary {
                username: "admin",
                created: database.admin_created,
                password_locked: database.admin_locked,
                must_change_password: database.admin_password.is_some(),
                temporary_password: database.admin_password.clone(),
            },
            notes,
        }
    }
}

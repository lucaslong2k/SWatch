use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use crate::utils::api_response::AppError;

use super::cli_doctor_checks::run_all_checks;
use super::cli_exit_codes::{
    EXIT_GENERAL_ERROR, EXIT_OK, paint_status_keyword, should_colorize_stdout,
};
use super::cli_json_output::render_json;
use super::cli_outcome::CliOutput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

impl CheckStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub id: &'static str,
    pub status: CheckStatus,
    pub measured: String,
    pub message: String,
    pub remediation: Option<String>,
}

impl DoctorCheck {
    pub fn new(
        id: &'static str,
        status: CheckStatus,
        measured: impl Into<String>,
        message: impl Into<String>,
        remediation: Option<&str>,
    ) -> Self {
        Self {
            id,
            status,
            measured: measured.into(),
            message: message.into(),
            remediation: remediation.map(ToOwned::to_owned),
        }
    }
}

pub struct DoctorContext {
    pub data_dir: PathBuf,
    pub preflight: bool,
    pub euid: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorSummary {
    pub pass: usize,
    pub warn: usize,
    pub fail: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub mode: &'static str,
    pub overall: CheckStatus,
    pub summary: DoctorSummary,
    pub checks: Vec<DoctorCheck>,
}

fn count(checks: &[DoctorCheck], status: CheckStatus) -> usize {
    checks.iter().filter(|c| c.status == status).count()
}

pub fn build_report(ctx: &DoctorContext) -> DoctorReport {
    let checks = run_all_checks(ctx);
    let summary = DoctorSummary {
        pass: count(&checks, CheckStatus::Pass),
        warn: count(&checks, CheckStatus::Warn),
        fail: count(&checks, CheckStatus::Fail),
    };
    let overall = if summary.fail > 0 {
        CheckStatus::Fail
    } else if summary.warn > 0 {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    };
    DoctorReport {
        mode: if ctx.preflight {
            "preflight"
        } else {
            "runtime"
        },
        overall,
        summary,
        checks,
    }
}

fn render_text(report: &DoctorReport, color: bool) -> String {
    let mut out = format!(
        "SWatch doctor ({}) — kết quả: {}\n",
        report.mode,
        paint_status_keyword(report.overall.label(), color)
    );
    for check in &report.checks {
        out.push_str(&format!(
            "[{}] {:<24} {} — {}\n",
            paint_status_keyword(check.status.label(), color),
            check.id,
            check.measured,
            check.message
        ));
        if let Some(fix) = &check.remediation {
            out.push_str(&format!("       khắc phục: {fix}\n"));
        }
    }
    out.push_str(&format!(
        "Tổng: {} PASS, {} WARN, {} FAIL\n",
        report.summary.pass, report.summary.warn, report.summary.fail
    ));
    out
}

pub fn run_doctor_command(
    data_dir: &Path,
    preflight: bool,
    json_output: bool,
) -> Result<CliOutput, AppError> {
    let ctx = DoctorContext {
        data_dir: data_dir.to_path_buf(),
        preflight,
        euid: unsafe { libc::geteuid() },
    };
    let report = build_report(&ctx);
    let exit_code = if report.overall == CheckStatus::Fail {
        EXIT_GENERAL_ERROR
    } else {
        EXIT_OK
    };
    let stdout = if json_output {
        render_json(&json!(report))?
    } else {
        render_text(&report, should_colorize_stdout(false))
    };
    Ok(CliOutput::with_exit_code(stdout, exit_code))
}

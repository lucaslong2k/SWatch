use serde_json::json;

use super::cli_command::CliInvocation;
use super::cli_json_output::render_json;

pub fn dry_run_output(inv: &CliInvocation) -> Option<String> {
    if !inv.dry_run || !inv.cmd.is_mutating() || inv.cmd.plans_own_dry_run() {
        return None;
    }
    let name = inv.cmd.name();
    if inv.json {
        return render_json(&json!({
            "dry_run": true,
            "command": name,
            "performed": false,
        }))
        .ok();
    }
    Some(format!(
        "[dry-run] Sẽ thực hiện `sw {name}` — không có thay đổi nào được ghi vào hệ thống.\n"
    ))
}

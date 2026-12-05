use crate::modules::system::updater_service::CURRENT_VERSION;

use super::cli_command_tree::{COMMAND_TREE, GLOBAL_FLAGS, find_command};

fn global_help_text() -> String {
    let mut out = format!(
        "Cách dùng: swatch|sw [lệnh] [tùy chọn]\nSWatch NVR v{CURRENT_VERSION} — quản trị máy chủ ghi hình dòng lệnh Unix\n\nChạy `sw` không đối số để xem bảng tóm tắt trạng thái.\n\nLệnh:\n"
    );
    for spec in COMMAND_TREE {
        out.push_str(&format!("  {:<13}{}\n", spec.name, spec.summary));
    }
    out.push_str("\nTùy chọn toàn cục:\n");
    for (flag, description) in GLOBAL_FLAGS {
        out.push_str(&format!("  {flag:<13}{description}\n"));
    }
    out.push_str("\nChạy `sw <lệnh> --help` để xem chi tiết từng lệnh.\n");
    out
}

pub fn help_text(topic: Option<&str>) -> String {
    let Some(spec) = topic.and_then(find_command) else {
        return global_help_text();
    };
    let mut out = format!(
        "Cách dùng: {}\n\n{}\n",
        spec.usage.join("\n           "),
        spec.summary
    );
    if !spec.flags.is_empty() {
        out.push_str(&format!("\nTùy chọn riêng: {}\n", spec.flags.join(" ")));
    }
    out
}

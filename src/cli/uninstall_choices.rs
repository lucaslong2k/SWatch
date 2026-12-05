use std::path::PathBuf;

use super::cli_command::UninstallOptions;
use super::uninstall_prompter::UninstallPrompter;
use super::uninstall_scanner::{UninstallInventory, VolumeInventory, format_human_bytes};
use crate::utils::dir_walker::TreeStats;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PurgeSelection {
    pub videos: bool,
    pub media: bool,
    pub db: bool,
    pub logs: bool,
    pub keep_db: bool,
}

impl PurgeSelection {
    pub fn all() -> Self {
        Self {
            videos: true,
            media: true,
            db: true,
            logs: true,
            keep_db: false,
        }
    }

    pub fn from_options(options: &UninstallOptions) -> Self {
        Self {
            videos: options.purge_videos,
            media: options.purge_media,
            db: options.purge_db,
            logs: options.purge_logs,
            keep_db: options.keep_db,
        }
    }

    fn purges_db(&self) -> bool {
        self.db && !self.keep_db
    }
}

#[derive(Debug, Clone, Default)]
pub struct UninstallChoices {
    pub video_volumes: Vec<PathBuf>,
    pub media: bool,
    pub db: bool,
    pub logs: bool,
    pub remove_account: bool,
}

fn describe(stats: TreeStats) -> String {
    format!("{} tệp, {}", stats.files, format_human_bytes(stats.bytes))
}

fn has_videos(volume: &VolumeInventory) -> bool {
    volume.present && volume.videos.files > 0
}

impl UninstallChoices {
    pub fn from_flags(
        inventory: &UninstallInventory,
        selection: PurgeSelection,
        account_created: bool,
    ) -> Self {
        let video_volumes = if selection.videos {
            inventory
                .volumes
                .iter()
                .map(|v| v.mount_path.clone())
                .collect()
        } else {
            Vec::new()
        };
        let mut choices = Self {
            video_volumes,
            media: selection.media,
            db: selection.purges_db(),
            logs: selection.logs,
            remove_account: false,
        };
        choices.remove_account = account_created && !choices.keeps_any_data(inventory);
        choices
    }

    pub fn from_prompts(
        inventory: &UninstallInventory,
        selection: PurgeSelection,
        account_created: bool,
        prompter: &mut dyn UninstallPrompter,
    ) -> Self {
        let mut choices = Self::from_flags(inventory, selection, false);
        if !selection.videos {
            for volume in inventory.volumes.iter().filter(|v| has_videos(v)) {
                let question = format!(
                    "Video SWatch tại {}: {}. XÓA VĨNH VIỄN?",
                    volume.mount_path.display(),
                    describe(volume.videos)
                );
                if prompter.confirm(&question) {
                    choices.video_volumes.push(volume.mount_path.clone());
                }
            }
        }
        if !selection.media && inventory.media.files > 0 {
            let question = format!(
                "Ảnh/snapshot/clip bằng chứng: {}. XÓA VĨNH VIỄN?",
                describe(inventory.media)
            );
            choices.media = prompter.confirm(&question);
        }
        if !selection.db && !selection.keep_db && inventory.db.files > 0 {
            let question = format!(
                "Cơ sở dữ liệu & sao lưu cấu hình: {}. Gợi ý: chạy trước `sudo swatch config backup --output <tệp>` rồi mới xóa. XÓA VĨNH VIỄN?",
                describe(inventory.db)
            );
            choices.db = prompter.confirm(&question);
        }
        if !selection.logs && inventory.logs.files > 0 {
            let question = format!("Tệp nhật ký: {}. XÓA VĨNH VIỄN?", describe(inventory.logs));
            choices.logs = prompter.confirm(&question);
        }
        if account_created {
            let question = if choices.keeps_any_data(inventory) {
                "Xóa tài khoản và nhóm hệ thống 'swatch'? (còn dữ liệu được giữ lại, các tệp đó sẽ mất chủ sở hữu)"
            } else {
                "Xóa tài khoản và nhóm hệ thống 'swatch'?"
            };
            choices.remove_account = prompter.confirm(question);
        }
        choices
    }

    pub fn purges_videos_of(&self, volume: &VolumeInventory) -> bool {
        self.video_volumes.contains(&volume.mount_path)
    }

    pub fn keeps_any_data(&self, inventory: &UninstallInventory) -> bool {
        inventory
            .volumes
            .iter()
            .any(|v| has_videos(v) && !self.purges_videos_of(v))
            || (inventory.media.files > 0 && !self.media)
            || (inventory.db.files > 0 && !self.db)
            || (inventory.logs.files > 0 && !self.logs)
    }
}

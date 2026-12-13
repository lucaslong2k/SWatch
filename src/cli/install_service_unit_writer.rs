use std::io;
use std::path::{Path, PathBuf};

use super::cli_runner::update_port_in_service_content;
use super::install_manifest::{DEFAULT_SYSTEM_DATA_DIR, unmap_system_path};
use super::install_undo_stack::UndoStack;

pub const SERVICE_UNIT_NAME: &str = "swatch.service";
pub const APPLY_PATH_UNIT_NAME: &str = "swatch-apply.path";
pub const APPLY_SERVICE_UNIT_NAME: &str = "swatch-apply.service";

const SERVICE_UNIT: &str = include_str!("../../deploy/swatch.service");
const APPLY_PATH_UNIT: &str = include_str!("../../deploy/swatch-apply.path");
const APPLY_SERVICE_UNIT: &str = include_str!("../../deploy/swatch-apply.service");
const UNIT_FILE_MODE: u32 = 0o644;

pub struct ServiceUnitSet {
    logical_data_dir: String,
    port: u16,
}

impl ServiceUnitSet {
    pub fn new(data_dir: &Path, port: u16) -> Self {
        Self {
            logical_data_dir: unmap_system_path(data_dir),
            port,
        }
    }

    fn with_data_dir(&self, template: &str) -> String {
        template.replace(DEFAULT_SYSTEM_DATA_DIR, &self.logical_data_dir)
    }

    pub fn units(&self) -> [(&'static str, String); 3] {
        [
            (
                SERVICE_UNIT_NAME,
                update_port_in_service_content(&self.with_data_dir(SERVICE_UNIT), self.port),
            ),
            (APPLY_PATH_UNIT_NAME, self.with_data_dir(APPLY_PATH_UNIT)),
            (
                APPLY_SERVICE_UNIT_NAME,
                self.with_data_dir(APPLY_SERVICE_UNIT),
            ),
        ]
    }

    pub fn write_all(&self, targets: &[PathBuf], undo: &mut UndoStack) -> io::Result<Vec<PathBuf>> {
        let mut written = Vec::new();
        for (name, content) in self.units() {
            let target = targets
                .iter()
                .find(|path| path.file_name().and_then(|n| n.to_str()) == Some(name))
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("Bản kê cài đặt không khai báo đơn vị {name}"),
                    )
                })?;
            undo.write_file(target, content.as_bytes(), UNIT_FILE_MODE)?;
            written.push(target.clone());
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_embed_port_and_logical_data_dir() {
        let set = ServiceUnitSet {
            logical_data_dir: "/srv/swatch-data".to_string(),
            port: 8085,
        };
        let units = set.units();
        assert!(
            units[0]
                .1
                .contains("--data-dir /srv/swatch-data --port 8085")
        );
        assert!(units[0].1.contains("WorkingDirectory=/srv/swatch-data"));
        assert!(
            units[1]
                .1
                .contains("PathExists=/srv/swatch-data/staged/apply-trigger.json")
        );
        assert!(units[2].1.contains("--data-dir /srv/swatch-data"));
        assert!(units.iter().all(|(_, body)| !body.contains('#')));
    }
}

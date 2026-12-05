use std::net::TcpListener;

use super::cli_exit_codes::CliError;
use super::cli_runner::fallback_port_candidates;

pub const DEFAULT_INSTALL_PORT: u16 = 8080;

pub fn port_is_free(port: u16) -> bool {
    TcpListener::bind(("0.0.0.0", port)).is_ok()
}

pub fn install_port_candidates(preferred: u16) -> Vec<u16> {
    std::iter::once(preferred)
        .chain(fallback_port_candidates(preferred))
        .collect()
}

pub fn pick_port_with(candidates: &[u16], is_free: impl Fn(u16) -> bool) -> Option<u16> {
    candidates.iter().copied().find(|port| is_free(*port))
}

pub fn pick_install_port(
    requested: Option<u16>,
    previous: Option<u16>,
) -> Result<u16, CliError> {
    if let Some(port) = requested {
        return if port_is_free(port) {
            Ok(port)
        } else {
            Err(CliError::general(format!(
                "Cổng {port} đang bị chiếm. Chọn cổng khác với --port hoặc bỏ cờ để tự dò cổng trống."
            )))
        };
    }
    let preferred = previous.unwrap_or(DEFAULT_INSTALL_PORT);
    pick_port_with(&install_port_candidates(preferred), port_is_free).ok_or_else(|| {
        CliError::general(
            "Không tìm được cổng trống trong dải 8080, 8081..=8099, 18080..=18099.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_follow_documented_order() {
        let list = install_port_candidates(8080);
        assert_eq!(list.first(), Some(&8080));
        assert_eq!(list[1], 8081);
        assert_eq!(list[19], 8099);
        assert_eq!(list[20], 18080);
        assert_eq!(list.last(), Some(&18099));
    }

    #[test]
    fn busy_default_falls_through_to_next_free_port() {
        let picked = pick_port_with(&install_port_candidates(8080), |p| p >= 8083);
        assert_eq!(picked, Some(8083));
        assert_eq!(pick_port_with(&[8080], |_| false), None);
    }
}

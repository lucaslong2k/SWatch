use std::os::unix::net::UnixDatagram;

fn resolve_socket_target() -> Option<String> {
    std::env::var("NOTIFY_SOCKET")
        .ok()
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty())
}

fn send_datagram(payload: &str) -> bool {
    let Some(target) = resolve_socket_target() else {
        return false;
    };
    let Ok(socket) = UnixDatagram::unbound() else {
        return false;
    };
    match target.strip_prefix('@') {
        Some(abstract_name) => send_abstract(&socket, abstract_name, payload),
        None => socket.send_to(payload.as_bytes(), &target).is_ok(),
    }
}

#[cfg(target_os = "linux")]
fn send_abstract(socket: &UnixDatagram, name: &str, payload: &str) -> bool {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::SocketAddr;
    SocketAddr::from_abstract_name(name.as_bytes())
        .and_then(|addr| socket.send_to_addr(payload.as_bytes(), &addr))
        .is_ok()
}

#[cfg(not(target_os = "linux"))]
fn send_abstract(_socket: &UnixDatagram, _name: &str, _payload: &str) -> bool {
    false
}

pub fn notify_ready(port: u16) -> bool {
    send_datagram(&format!("READY=1\nSTATUS=Đang phục vụ tại cổng {port}"))
}

pub fn notify_watchdog() -> bool {
    send_datagram("WATCHDOG=1")
}

pub fn notify_stopping() -> bool {
    send_datagram("STOPPING=1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_without_socket_env_is_noop_false() {
        if std::env::var("NOTIFY_SOCKET").is_err() {
            assert!(!notify_ready(8080));
            assert!(!notify_watchdog());
            assert!(!notify_stopping());
        }
    }

    #[test]
    fn datagram_reaches_filesystem_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notify.sock");
        let listener = UnixDatagram::bind(&path).unwrap();
        listener
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let sender = UnixDatagram::unbound().unwrap();
        assert!(sender.send_to(b"WATCHDOG=1", &path).is_ok());
        let mut buf = [0u8; 64];
        let n = listener.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"WATCHDOG=1");
    }
}

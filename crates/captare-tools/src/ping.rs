//! Whether a server on the internet answers, and how fast (ShareX "Network monitor").

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Public name servers: they answer pings, and connections on port 53.
pub const CLOUDFLARE: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
pub const GOOGLE: Ipv4Addr = Ipv4Addr::new(8, 8, 8, 8);
pub const QUAD9: Ipv4Addr = Ipv4Addr::new(9, 9, 9, 9);

/// Ask all of `servers` at once; how long the fastest took, `None` when nobody answered
/// within `timeout`.
pub fn fastest(servers: &[Ipv4Addr], timeout: Duration) -> Option<Duration> {
    if let [one] = servers {
        return ping(*one, timeout);
    }
    let (tx, rx) = mpsc::channel();
    for s in servers.iter().copied() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            // The first answer ended the wait: nobody listens to the others.
            let _ = tx.send(ping(s, timeout));
        });
    }
    drop(tx);
    rx.into_iter().flatten().next()
}

/// How long `server` took to answer.
fn ping(server: Ipv4Addr, timeout: Duration) -> Option<Duration> {
    match echo(server, timeout) {
        Ok(took) => took,
        Err(e) => {
            log::debug!("no ping on this system ({e:#}), connecting instead");
            connect(SocketAddr::from((server, 53)), timeout)
        }
    }
}

/// How long opening a connection takes: one round trip, as a ping.
fn connect(to: SocketAddr, timeout: Duration) -> Option<Duration> {
    let start = Instant::now();
    TcpStream::connect_timeout(&to, timeout).ok().map(|_| start.elapsed())
}

/// An ICMP echo. `Err`: this system doesn't allow it.
#[cfg(windows)]
fn echo(server: Ipv4Addr, timeout: Duration) -> anyhow::Result<Option<Duration>> {
    use windows::Win32::NetworkManagement::IpHelper::{ICMP_ECHO_REPLY, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho};
    let data = *b"captare ping";
    // Room for the reply, its data and an ICMP error (8 bytes), aligned for the reply.
    let mut reply = [0u64; 16];
    let size = std::mem::size_of_val(&reply);
    debug_assert!(size >= std::mem::size_of::<ICMP_ECHO_REPLY>() + data.len() + 8);
    // SAFETY: the buffers outlive the call, which waits for the answer, and their sizes are
    // the ones given; the handle is closed once.
    unsafe {
        let icmp = IcmpCreateFile()?;
        let start = Instant::now();
        let n = IcmpSendEcho(icmp, u32::from_ne_bytes(server.octets()), data.as_ptr().cast(), data.len() as u16, None, reply.as_mut_ptr().cast(), size as u32, timeout.as_millis() as u32);
        let took = start.elapsed();
        let _ = IcmpCloseHandle(icmp);
        // A router's "unreachable" counts as a reply too: status 0 is the server's own.
        let answered = n > 0 && (*reply.as_ptr().cast::<ICMP_ECHO_REPLY>()).Status == 0;
        Ok(answered.then_some(took))
    }
}

#[cfg(target_os = "linux")]
fn echo(server: Ipv4Addr, timeout: Duration) -> anyhow::Result<Option<Duration>> {
    use std::os::fd::FromRawFd;
    // SAFETY: a new socket, owned by the `UdpSocket` from here on, which only uses it as a
    // datagram socket, as it is.
    let socket = unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::IPPROTO_ICMP);
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        std::net::UdpSocket::from_raw_fd(fd)
    };
    let start = Instant::now();
    // Without a network even this fails: no answer, rather than no ping.
    if socket.connect((server, 0)).is_err() {
        return Ok(None);
    }
    // Echo request; the kernel fills in the checksum and the identifier.
    if socket.send(b"\x08\0\0\0\0\0\0\x01captare ping").is_err() {
        return Ok(None);
    }
    let mut buf = [0u8; 64];
    loop {
        let Some(left) = timeout.checked_sub(start.elapsed()).filter(|d| !d.is_zero()) else { return Ok(None) };
        socket.set_read_timeout(Some(left))?;
        match socket.recv(&mut buf) {
            // Echo reply.
            Ok(n) if n >= 8 && buf[0] == 0 => return Ok(Some(start.elapsed())),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(None),
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn echo(_: Ipv4Addr, _: Duration) -> anyhow::Result<Option<Duration>> {
    anyhow::bail!("not available on this system")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_computer_answers() {
        assert!(ping(Ipv4Addr::LOCALHOST, Duration::from_secs(5)).is_some() || cfg!(not(windows)), "Windows answers its own pings");
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(connect(l.local_addr().unwrap(), Duration::from_secs(5)).is_some());
    }

    #[test]
    fn nobody_answers_for_no_servers() {
        assert_eq!(fastest(&[], Duration::from_secs(1)), None);
    }
}

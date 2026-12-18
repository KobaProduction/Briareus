//! Inert capability probe for a provisioned test runner. Never issues a quality receipt.
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::time::Duration;

fn namespace_id(name: &str) -> Option<u64> {
    name.strip_prefix("net:[")?.strip_suffix(']')?.parse().ok()
}

fn separate_network(parent: &str, observed: &str) -> bool {
    match (namespace_id(parent), namespace_id(observed)) {
        (Some(parent), Some(observed)) => parent > 0 && observed > 0 && parent != observed,
        _ => false,
    }
}

fn loopback_only(devices: &str) -> bool {
    let names = devices
        .lines()
        .skip(2)
        .map(|line| line.split_once(':').map(|(name, _)| name.trim()));
    names.eq([Some("lo")])
}

fn ipv4_routes_local(routes: &str) -> bool {
    routes
        .lines()
        .skip(1)
        .all(|line| line.split_whitespace().next() == Some("lo"))
}

fn ipv6_routes_local(routes: &str) -> bool {
    routes
        .lines()
        .all(|line| line.split_whitespace().last() == Some("lo"))
}

fn status_field<'a>(status: &'a str, label: &str) -> Option<&'a str> {
    status.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key == label).then_some(value.trim())
    })
}

fn unprivileged_uid(status: &str) -> bool {
    let Some(value) = status_field(status, "Uid") else {
        return false;
    };
    let ids: Vec<_> = value.split_whitespace().collect();
    matches!(ids.as_slice(), [real, effective, saved, fs]
        if real.parse::<u32>().is_ok_and(|uid| uid > 0)
        && real == effective && real == saved && real == fs)
}

fn no_privilege(status: &str) -> bool {
    let capabilities = ["CapInh", "CapPrm", "CapEff", "CapAmb", "CapBnd"];
    unprivileged_uid(status)
        && status_field(status, "NoNewPrivs") == Some("1")
        && capabilities.into_iter().all(|label| {
            status_field(status, label).and_then(|value| u64::from_str_radix(value, 16).ok())
                == Some(0)
        })
}

fn ensure(condition: bool, message: &'static str) -> io::Result<()> {
    condition
        .then_some(())
        .ok_or_else(|| io::Error::other(message))
}

fn ipv6_routes() -> io::Result<String> {
    match fs::read_to_string("/proc/net/ipv6_route") {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn check_boundary(parent: &str) -> io::Result<()> {
    let observed = fs::read_link("/proc/self/ns/net")?;
    ensure(
        observed
            .to_str()
            .is_some_and(|id| separate_network(parent, id)),
        "new network namespace not verified",
    )?;
    ensure(
        loopback_only(&fs::read_to_string("/proc/net/dev")?)
            && ipv4_routes_local(&fs::read_to_string("/proc/net/route")?)
            && ipv6_routes_local(&ipv6_routes()?),
        "non-loopback interfaces or routes present",
    )?;
    ensure(
        no_privilege(&fs::read_to_string("/proc/self/status")?),
        "UID, capability drop or NoNewPrivs not verified",
    )
}

fn loopback_probe() -> io::Result<()> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    let timeout = Duration::from_secs(2);
    let mut client = TcpStream::connect_timeout(&listener.local_addr()?, timeout)?;
    let (mut peer, _) = listener.accept()?;
    client.set_write_timeout(Some(timeout))?;
    peer.set_read_timeout(Some(timeout))?;
    client.write_all(b"gate")?;
    let mut received = [0; 4];
    peer.read_exact(&mut received)?;
    ensure(&received == b"gate", "loopback fixture mismatch")
}

fn main() -> io::Result<()> {
    let [_, parent]: [String; 2] = std::env::args()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| io::Error::other("expected exactly one trusted parent namespace identity"))?;
    check_boundary(&parent)?;
    loopback_probe()?;
    println!("Inert loopback preflight passed. No full Quality Gate ran; no receipt was written.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "Uid:\t1200\t1200\t1200\t1200\nNoNewPrivs:\t1\n\
        CapInh:\t00\nCapPrm:\t00\nCapEff:\t00\nCapAmb:\t00\nCapBnd:\t00\n";

    #[test]
    fn refuses_missing_or_same_namespace() {
        assert!(separate_network("net:[41]", "net:[42]"));
        assert!(!separate_network("net:[41]", "net:[41]"));
        assert!(!separate_network("invalid", "net:[42]"));
    }

    #[test]
    fn refuses_non_loopback_interfaces_and_routes() {
        assert!(loopback_only("h\nh\n lo: 0\n"));
        assert!(!loopback_only("h\nh\n lo: 0\n eth0: 0\n"));
        assert!(ipv4_routes_local("header\nlo 00\n"));
        assert!(!ipv4_routes_local("header\neth0 00\n"));
        assert!(ipv6_routes_local("route lo\n"));
        assert!(!ipv6_routes_local("route eth0\n"));
    }

    #[test]
    fn refuses_root_capabilities_or_missing_no_new_privileges() {
        assert!(no_privilege(STATUS));
        assert!(!no_privilege(&STATUS.replace("1200", "0")));
        assert!(!no_privilege(&STATUS.replace("CapBnd:\t00", "CapBnd:\t01")));
        assert!(!no_privilege(
            &STATUS.replace("NoNewPrivs:\t1", "NoNewPrivs:\t0")
        ));
    }
}

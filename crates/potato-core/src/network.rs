//! The private network: macOS reaches the internet, but neither this PC nor
//! other devices around it.
//!
//! QEMU's own network treats a connection to its gateway as one to this PC, so
//! macOS could use every local program, the VM's control port included. Here the
//! only way from the network card to that network leads through this filter. When
//! the filter stops, macOS is offline.

use std::{
    io::{self, BufReader, BufWriter, Read, Write},
    net::{Ipv4Addr, Shutdown, TcpStream},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};

use crate::sharing::Switches;

/// Shown in macOS as the network's domain.
pub const NAME: &str = "PotatoVM";
/// QEMU's gateway and DNS server.
const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// More than any Ethernet frame that QEMU sends.
const LONGEST_FRAME: usize = 0x2_0000;

/// The local ports between QEMU and the filter: the network card's and the
/// network's. They follow the control port.
pub fn ports(control_port: u16) -> [u16; 2] {
    [control_port + 1, control_port + 2]
}

/// Passes frames on until QEMU ends. macOS reaches `shared_port` on this PC
/// while sharing is on.
pub fn run(ports: [u16; 2], shared_port: u16, sharing: &Switches) -> Result<()> {
    let [card, network] = ports.map(connect);
    let (card, network) = (card?, network?);
    let (mut from_network, mut to_card) = (network.try_clone()?, card.try_clone()?);
    let back = thread::spawn(move || {
        let _ = io::copy(&mut from_network, &mut to_card);
        let _ = to_card.shutdown(Shutdown::Both);
    });
    let result = filter(&card, &network, || sharing.any().then_some(shared_port));
    let _ = network.shutdown(Shutdown::Both);
    let _ = back.join();
    result.context("the private network stopped")
}

fn connect(port: u16) -> Result<TcpStream> {
    const TRIES: usize = 20;
    let mut result = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    for _ in 1..TRIES {
        if result.is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
        result = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    }
    let stream = result.context("cannot reach the VM's network")?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

/// QEMU puts the length before each frame, as four bytes.
fn filter(
    from: impl Read,
    to: impl Write,
    shared_port: impl Fn() -> Option<u16>,
) -> io::Result<()> {
    let mut from = BufReader::with_capacity(LONGEST_FRAME, from);
    let mut to = BufWriter::with_capacity(LONGEST_FRAME, to);
    let mut frame = Vec::new();
    loop {
        let mut length = [0; 4];
        match from.read_exact(&mut length) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            result => result?,
        }
        let size = u32::from_be_bytes(length) as usize;
        if size > LONGEST_FRAME {
            return Err(io::ErrorKind::InvalidData.into());
        }
        frame.resize(size, 0);
        from.read_exact(&mut frame)?;
        if allowed(&frame, shared_port()) {
            to.write_all(&length)?;
            to.write_all(&frame)?;
        }
        // Frames that already wait go out together.
        if from.buffer().is_empty() {
            to.flush()?;
        }
    }
}

/// Whether macOS may send this Ethernet frame. Everything unknown stays out.
fn allowed(frame: &[u8], shared_port: Option<u16>) -> bool {
    const ARP: [u8; 2] = [0x08, 0x06];
    const IPV4: [u8; 2] = [0x08, 0x00];
    match frame.get(12..14) {
        Some(kind) if kind == ARP => true,
        Some(kind) if kind == IPV4 => allowed_packet(&frame[14..], shared_port),
        _ => false,
    }
}

fn allowed_packet(packet: &[u8], shared_port: Option<u16>) -> bool {
    const TCP: u8 = 6;
    const UDP: u8 = 17;
    const DNS_PORT: u16 = 53;
    const DHCP_PORT: u16 = 67;
    if packet.len() < 20 || packet[0] >> 4 != 4 {
        return false;
    }
    let target = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
    if is_public(target) {
        return true;
    }
    // Only the first part of a split packet names its port.
    if u16::from_be_bytes([packet[6], packet[7]]) & 0x3fff != 0 {
        return false;
    }
    let header = usize::from(packet[0] & 0xf) * 4;
    let Some(content) = packet.get(header.max(20)..) else {
        return false;
    };
    let Some(port) = content.get(2..4) else {
        return false;
    };
    let port = u16::from_be_bytes([port[0], port[1]]);
    match packet[9] {
        TCP if target == DNS && port == DNS_PORT => true,
        TCP if target == GATEWAY && Some(port) == shared_port => true,
        // Answers to a connection from this PC, which `ssh_port` allows. They
        // have the ACK flag; QEMU starts a new connection only without it.
        TCP if target == GATEWAY => content.get(13).is_some_and(|flags| flags & 0x10 != 0),
        UDP if target == DNS => port == DNS_PORT,
        UDP if target == GATEWAY || target == Ipv4Addr::BROADCAST => port == DHCP_PORT,
        _ => false,
    }
}

fn is_public(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(a == 0
        || a >= 224
        || address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        // Shared by providers, and by VPNs such as Tailscale.
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(protocol: u8, target: [u8; 4], port: u16, flags: u8) -> Vec<u8> {
        let mut frame = vec![0; 12];
        frame.extend([0x08, 0x00]);
        let mut packet = [0; 40];
        packet[0] = 0x45;
        packet[9] = protocol;
        packet[16..20].copy_from_slice(&target);
        packet[22..24].copy_from_slice(&port.to_be_bytes());
        packet[33] = flags;
        frame.extend(packet);
        frame
    }

    /// Without sharing.
    fn allowed(frame: &[u8]) -> bool {
        super::allowed(frame, None)
    }

    const SYN: u8 = 2;
    const ACK: u8 = 16;

    #[test]
    fn only_the_internet_is_open() {
        for target in [[1, 1, 1, 1], [17, 253, 144, 10], [172, 32, 0, 1]] {
            assert!(allowed(&frame(6, target, 443, SYN)), "{target:?}");
            assert!(allowed(&frame(17, target, 443, 0)), "{target:?}");
        }
        for target in [
            [10, 0, 2, 2],
            [10, 0, 2, 3],
            [10, 0, 2, 99],
            [127, 0, 0, 1],
            [192, 168, 1, 1],
            [172, 16, 0, 1],
            [169, 254, 1, 1],
            [100, 100, 1, 1],
            [224, 0, 0, 251],
            [255, 255, 255, 255],
            [0, 0, 0, 0],
        ] {
            assert!(!allowed(&frame(6, target, 4455, SYN)), "{target:?}");
            assert!(!allowed(&frame(17, target, 5353, 0)), "{target:?}");
            assert!(!allowed(&frame(1, target, 0, 0)), "{target:?}");
        }
    }

    #[test]
    fn the_networks_own_services_work() {
        assert!(allowed(&frame(17, [255; 4], 67, 0)));
        assert!(allowed(&frame(17, GATEWAY.octets(), 67, 0)));
        assert!(allowed(&frame(17, DNS.octets(), 53, 0)));
        assert!(allowed(&frame(6, DNS.octets(), 53, SYN)));
        assert!(allowed(&frame(6, GATEWAY.octets(), 50000, SYN | ACK)));
        assert!(allowed(&frame(6, GATEWAY.octets(), 50000, ACK)));
        let mut arp = vec![0; 42];
        arp[12..14].copy_from_slice(&[0x08, 0x06]);
        assert!(allowed(&arp));
    }

    #[test]
    fn sharing_opens_one_port() {
        let port = Some(4458);
        assert!(super::allowed(&frame(6, GATEWAY.octets(), 4458, SYN), port));
        assert!(!allowed(&frame(6, GATEWAY.octets(), 4458, SYN)));
        for blocked in [
            frame(6, GATEWAY.octets(), 4455, SYN),
            frame(17, GATEWAY.octets(), 4458, 0),
            frame(6, DNS.octets(), 4458, SYN),
            frame(6, [192, 168, 1, 1], 4458, SYN),
        ] {
            assert!(!super::allowed(&blocked, port));
        }
    }

    #[test]
    fn tricks_stay_out() {
        // A later part of a split packet has no port to check.
        let mut split = frame(17, DNS.octets(), 53, 0);
        split[21] = 1;
        assert!(!allowed(&split));
        let mut ipv6 = frame(6, [1, 1, 1, 1], 443, SYN);
        ipv6[12..14].copy_from_slice(&[0x86, 0xdd]);
        assert!(!allowed(&ipv6));
        let full = frame(6, GATEWAY.octets(), 4455, SYN);
        for length in 0..full.len() {
            assert!(!allowed(&full[..length]), "{length}");
        }
    }

    #[test]
    fn passes_whole_frames_on() {
        let good = frame(6, [1, 1, 1, 1], 443, SYN);
        let bad = frame(6, [192, 168, 1, 1], 80, SYN);
        let mut input = Vec::new();
        for frame in [&good, &bad, &good] {
            input.extend((frame.len() as u32).to_be_bytes());
            input.extend(frame);
        }
        let mut output = Vec::new();
        filter(&input[..], &mut output, || None).unwrap();
        let one = input.len() / 3;
        assert_eq!(output, [&input[..one], &input[2 * one..]].concat());
        assert!(filter(&[255; 8][..], io::sink(), || None).is_err());
    }
}

use rhetsim_virtio_net::user::*;
use rhetsim_virtio_net::NetBackend;
use rhetsim_virtio_net::NullKicker;
use std::net::Ipv4Addr;
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const GATEWAY_IP: Ipv4Addr = VHOST;
const GATEWAY_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
const BROADCAST_MAC: [u8; 6] = [0xff; 6];

const PROTO_ICMP: u8 = 1;
const PROTO_TCP: u8 = 6;
const PROTO_UDP: u8 = 17;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_ACK: u8 = 0x10;

fn backend() -> UserBackend {
    UserBackend::new(Arc::new(NullKicker)).unwrap()
}

fn wait_for<F: Fn(&[u8]) -> bool>(backend: &mut UserBackend, predicate: F) -> Vec<u8> {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        while let Some(frame) = backend.receive() {
            if predicate(&frame) {
                return frame;
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for a frame");
}

fn ethernet(destination: [u8; 6], source: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(&destination);
    frame.extend_from_slice(&source);
    frame.extend_from_slice(&ethertype.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0u32;
    let (chunks, remainder) = bytes.as_chunks::<2>();
    for chunk in chunks {
        sum += u32::from(u16::from_be_bytes(*chunk));
    }
    if let [last] = remainder {
        sum += u32::from(*last) << 8;
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn transport_checksum(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, segment: &[u8]) -> u16 {
    let mut pseudo = Vec::with_capacity(12 + segment.len());
    pseudo.extend_from_slice(&src.octets());
    pseudo.extend_from_slice(&dst.octets());
    pseudo.push(0);
    pseudo.push(protocol);
    pseudo.extend_from_slice(&(segment.len() as u16).to_be_bytes());
    pseudo.extend_from_slice(segment);
    let sum = checksum(&pseudo);
    if sum == 0 {
        0xffff
    } else {
        sum
    }
}

fn build_ipv4(src: Ipv4Addr, dst: Ipv4Addr, protocol: u8, payload: &[u8]) -> Vec<u8> {
    let total = 20 + payload.len();
    let mut packet = vec![0u8; total];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    packet[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
    packet[8] = 64;
    packet[9] = protocol;
    packet[12..16].copy_from_slice(&src.octets());
    packet[16..20].copy_from_slice(&dst.octets());
    let header_checksum = checksum(&packet[..20]);
    packet[10..12].copy_from_slice(&header_checksum.to_be_bytes());
    packet[20..].copy_from_slice(payload);
    packet
}

fn build_udp(
    src: Ipv4Addr,
    dst: Ipv4Addr,
    source_port: u16,
    destination_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let length = 8 + payload.len();
    let mut segment = vec![0u8; length];
    segment[0..2].copy_from_slice(&source_port.to_be_bytes());
    segment[2..4].copy_from_slice(&destination_port.to_be_bytes());
    segment[4..6].copy_from_slice(&(length as u16).to_be_bytes());
    segment[8..].copy_from_slice(payload);
    let value = transport_checksum(src, dst, PROTO_UDP, &segment);
    segment[6..8].copy_from_slice(&value.to_be_bytes());
    segment
}

struct TcpSegment<'a> {
    src: Ipv4Addr,
    dst: Ipv4Addr,
    source_port: u16,
    destination_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &'a [u8],
}

fn build_tcp(tcp: TcpSegment<'_>) -> Vec<u8> {
    let TcpSegment {
        src,
        dst,
        source_port,
        destination_port,
        seq,
        ack,
        flags,
        window,
        payload,
    } = tcp;
    let mut segment = vec![0u8; 20 + payload.len()];
    segment[0..2].copy_from_slice(&source_port.to_be_bytes());
    segment[2..4].copy_from_slice(&destination_port.to_be_bytes());
    segment[4..8].copy_from_slice(&seq.to_be_bytes());
    segment[8..12].copy_from_slice(&ack.to_be_bytes());
    segment[12] = 5 << 4;
    segment[13] = flags;
    segment[14..16].copy_from_slice(&window.to_be_bytes());
    segment[20..].copy_from_slice(payload);
    let value = transport_checksum(src, dst, PROTO_TCP, &segment);
    segment[16..18].copy_from_slice(&value.to_be_bytes());
    segment
}

fn parse_ipv4(packet: &[u8]) -> (Ipv4Addr, Ipv4Addr, u8, &[u8]) {
    assert_eq!(packet[0] >> 4, 4);
    let header_len = usize::from(packet[0] & 0x0f) * 4;
    // The IP total length excludes Ethernet padding, which some slirp
    // builds append to short frames.
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    let src = Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]);
    let dst = Ipv4Addr::new(packet[16], packet[17], packet[18], packet[19]);
    let end = total_len.clamp(header_len, packet.len());
    (src, dst, packet[9], &packet[header_len..end])
}

struct TcpView<'a> {
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &'a [u8],
}

fn parse_tcp(bytes: &[u8]) -> TcpView<'_> {
    let header_len = usize::from(bytes[12] >> 4) * 4;
    TcpView {
        seq: u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
        ack: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
        flags: bytes[13],
        payload: &bytes[header_len..],
    }
}

fn arp_request(sender_mac: [u8; 6], sender_ip: Ipv4Addr, target_ip: Ipv4Addr) -> Vec<u8> {
    let mut arp = vec![0u8; 28];
    arp[0..2].copy_from_slice(&[0, 1]);
    arp[2..4].copy_from_slice(&[0x08, 0x00]);
    arp[4] = 6;
    arp[5] = 4;
    arp[6..8].copy_from_slice(&[0, 1]);
    arp[8..14].copy_from_slice(&sender_mac);
    arp[14..18].copy_from_slice(&sender_ip.octets());
    arp[24..28].copy_from_slice(&target_ip.octets());
    ethernet(BROADCAST_MAC, sender_mac, 0x0806, &arp)
}

fn dhcp_discover(xid: u32, client_mac: [u8; 6]) -> Vec<u8> {
    let mut bootp = vec![0u8; 240];
    bootp[0] = 1;
    bootp[1] = 1;
    bootp[2] = 6;
    bootp[4..8].copy_from_slice(&xid.to_be_bytes());
    bootp[10..12].copy_from_slice(&0x8000u16.to_be_bytes());
    bootp[28..34].copy_from_slice(&client_mac);
    bootp[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
    bootp.extend_from_slice(&[53, 1, 1, 255]);
    while bootp.len() < 300 {
        bootp.push(0);
    }
    let datagram = build_udp(Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, 68, 67, &bootp);
    let packet = build_ipv4(
        Ipv4Addr::UNSPECIFIED,
        Ipv4Addr::BROADCAST,
        PROTO_UDP,
        &datagram,
    );
    ethernet(BROADCAST_MAC, client_mac, 0x0800, &packet)
}

fn prime_arp(backend: &mut UserBackend) {
    backend.transmit(&arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP));
    wait_for(backend, |frame| {
        frame.len() >= 42 && frame[12] == 0x08 && frame[13] == 0x06
    });
}

fn guest_tcp(
    source_port: u16,
    destination_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let segment = build_tcp(TcpSegment {
        src: GUEST_IP,
        dst: GATEWAY_IP,
        source_port,
        destination_port,
        seq,
        ack,
        flags,
        window: 65535,
        payload,
    });
    let packet = build_ipv4(GUEST_IP, GATEWAY_IP, PROTO_TCP, &segment);
    ethernet(GATEWAY_MAC, GUEST_MAC, 0x0800, &packet)
}

#[test]
fn arp_for_the_gateway_is_answered() {
    let mut backend = backend();
    backend.transmit(&arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP));
    let reply = wait_for(&mut backend, |frame| {
        frame.len() >= 42 && frame[12] == 0x08 && frame[13] == 0x06
    });
    assert_eq!(&reply[0..6], &GUEST_MAC);
    let arp = &reply[14..];
    assert_eq!(&arp[6..8], &[0, 2]);
    assert_eq!(&arp[8..14], &GATEWAY_MAC);
    assert_eq!(&arp[14..18], &GATEWAY_IP.octets());
    assert_eq!(&arp[18..24], &GUEST_MAC);
    assert_eq!(&arp[24..28], &GUEST_IP.octets());
}

#[test]
fn dhcp_discover_gets_an_offer() {
    let mut backend = backend();
    let xid = 0x1234_5678;
    backend.transmit(&dhcp_discover(xid, GUEST_MAC));
    let reply = wait_for(&mut backend, |frame| {
        frame.len() >= 42 && frame[12] == 0x08 && frame[13] == 0x00
    });
    let (_, _, protocol, udp) = parse_ipv4(&reply[14..]);
    assert_eq!(protocol, PROTO_UDP);
    assert_eq!(u16::from_be_bytes([udp[0], udp[1]]), 67);
    assert_eq!(u16::from_be_bytes([udp[2], udp[3]]), 68);
    let bootp = &udp[8..];
    assert_eq!(bootp[0], 2);
    assert_eq!(&bootp[4..8], &xid.to_be_bytes());
    assert_eq!(&bootp[16..20], &GUEST_IP.octets());
    assert_eq!(&bootp[28..34], &GUEST_MAC);
    let mut options = &bootp[240..];
    let mut found = false;
    while options.len() >= 2 && options[0] != 255 {
        let length = usize::from(options[1]);
        if options[0] == 53 && length == 1 && options[2] == 2 {
            found = true;
        }
        options = &options[2 + length..];
    }
    assert!(found, "DHCP offer message type");
}

#[test]
fn icmp_echo_to_the_gateway_is_answered() {
    let mut backend = backend();
    prime_arp(&mut backend);
    let mut echo = vec![8, 0, 0, 0, 0x12, 0x34, 0, 1];
    echo.extend_from_slice(b"ping");
    let sum = checksum(&echo);
    echo[2..4].copy_from_slice(&sum.to_be_bytes());
    let packet = build_ipv4(GUEST_IP, GATEWAY_IP, PROTO_ICMP, &echo);
    backend.transmit(&ethernet(GATEWAY_MAC, GUEST_MAC, 0x0800, &packet));
    let reply = wait_for(&mut backend, |frame| {
        frame.len() > 42 && frame[12] == 0x08 && frame[13] == 0x00 && frame[23] == PROTO_ICMP
    });
    let (src, dst, _, payload) = parse_ipv4(&reply[14..]);
    assert_eq!(src, GATEWAY_IP);
    assert_eq!(dst, GUEST_IP);
    assert_eq!(payload[0], 0);
    // Some slirp builds include the trailing Ethernet padding in the
    // echoed ICMP payload; the identifier, sequence and data must match.
    assert!(payload.len() >= echo.len());
    assert_eq!(&payload[4..echo.len()], &echo[4..]);
}

#[test]
fn ipv4_parser_ignores_ethernet_padding() {
    let mut packet = build_ipv4(GUEST_IP, GATEWAY_IP, PROTO_ICMP, b"ping");
    packet.extend_from_slice(&[0u8; 14]);
    let (_, _, _, payload) = parse_ipv4(&packet);
    assert_eq!(payload, b"ping");
}

#[test]
fn tcp_proxy_connects_and_transfers_data() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        use std::io::Write;
        stream.write_all(b"hello from host").unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        thread::sleep(Duration::from_millis(200));
    });

    let mut backend = backend();
    prime_arp(&mut backend);
    let guest_port = 40000;
    let guest_seq = 1000;
    backend.transmit(&guest_tcp(guest_port, port, guest_seq, 0, TCP_SYN, &[]));
    let synack = wait_for(&mut backend, |frame| {
        if frame.len() < 54 || frame[12] != 0x08 || frame[13] != 0x00 {
            return false;
        }
        let (_, _, protocol, tcp) = parse_ipv4(&frame[14..]);
        protocol == PROTO_TCP && parse_tcp(tcp).flags & (TCP_SYN | TCP_ACK) == (TCP_SYN | TCP_ACK)
    });
    let (_, _, _, tcp) = parse_ipv4(&synack[14..]);
    let segment = parse_tcp(tcp);
    assert_eq!(segment.ack, guest_seq + 1);
    let server_seq = segment.seq;
    backend.transmit(&guest_tcp(
        guest_port,
        port,
        guest_seq + 1,
        server_seq + 1,
        TCP_ACK,
        &[],
    ));
    let data = wait_for(&mut backend, |frame| {
        if frame.len() < 54 || frame[12] != 0x08 || frame[13] != 0x00 {
            return false;
        }
        let (_, _, protocol, tcp) = parse_ipv4(&frame[14..]);
        protocol == PROTO_TCP && !parse_tcp(tcp).payload.is_empty()
    });
    let (_, _, _, tcp) = parse_ipv4(&data[14..]);
    let segment = parse_tcp(tcp);
    assert_eq!(segment.payload, b"hello from host");
    assert_eq!(segment.seq, server_seq + 1);
    let data_end = segment.seq.wrapping_add(segment.payload.len() as u32);
    backend.transmit(&guest_tcp(
        guest_port,
        port,
        guest_seq + 1,
        data_end,
        TCP_ACK,
        &[],
    ));
    let fin = wait_for(&mut backend, |frame| {
        if frame.len() < 54 || frame[12] != 0x08 || frame[13] != 0x00 {
            return false;
        }
        let (_, _, protocol, tcp) = parse_ipv4(&frame[14..]);
        protocol == PROTO_TCP && parse_tcp(tcp).flags & TCP_FIN != 0
    });
    let (_, _, _, tcp) = parse_ipv4(&fin[14..]);
    assert_eq!(parse_tcp(tcp).seq, data_end);
    backend.transmit(&guest_tcp(
        guest_port,
        port,
        guest_seq + 1,
        data_end.wrapping_add(1),
        TCP_ACK | TCP_FIN,
        &[],
    ));
    server.join().unwrap();
}

#[test]
fn user_tx_queue_is_bounded() {
    let mut backend = backend();
    let frame = arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP);
    for _ in 0..(MAX_USER_TX_QUEUE * 4) {
        backend.transmit(&frame);
    }
    drop(backend);
}

#[test]
fn dropping_backends_rejoins_slirp_workers() {
    for _ in 0..4 {
        let backend = backend();
        drop(backend);
    }
}

#[test]
fn slirp_backend_accepts_a_simulation_clock() {
    let clock = rhetsim_kit::Clock::manual();
    let mut backend = UserBackend::with_clock(Arc::new(NullKicker), clock.clone()).unwrap();
    backend.transmit(&arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP));
    let reply = wait_for(&mut backend, |frame| {
        frame.len() >= 42 && frame[12] == 0x08 && frame[13] == 0x06
    });
    assert_eq!(&reply[0..6], &GUEST_MAC);
    // Advancing simulation time wakes the slirp worker without host time.
    clock.advance_by(1_000_000_000);
    clock.advance_to(2_000_000_000).unwrap();
    drop(backend);
}

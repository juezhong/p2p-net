//! Minimal IPv4 header parsing for the data plane (SPEC §5.2, §5.3).
//!
//! v0.1 carries one complete IPv4 packet per DATAGRAM with no application
//! header (SPEC §5.1), so the data plane only needs the destination address,
//! the packet length and the DF flag. No checksum is verified here; the inner
//! protocol stack does that after the packet is written to the TUN device.

use std::net::Ipv4Addr;

/// Fixed IPv4 header length in bytes.
pub const IPV4_MIN_HEADER_LEN: usize = 20;

/// Fields the data plane needs from an IPv4 packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Header {
    /// Source address.
    pub source: Ipv4Addr,
    /// Destination address used for peer lookup.
    pub destination: Ipv4Addr,
    /// Header length in bytes (`IHL * 4`).
    pub header_len: usize,
    /// Total packet length declared in the header.
    pub total_len: usize,
    /// Whether the "don't fragment" flag is set.
    pub dont_fragment: bool,
    /// Inner protocol number (ICMP, TCP, UDP, ...).
    pub protocol: u8,
}

/// Why a packet could not be interpreted as an IPv4 packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PacketParseError {
    /// The buffer is shorter than a minimal IPv4 header.
    #[error("packet shorter than the 20-byte IPv4 header")]
    TooShort,
    /// The IP version nibble is not 4.
    #[error("packet is not IPv4")]
    NotIpv4,
    /// `IHL` is below 5 or points past the end of the buffer.
    #[error("invalid IPv4 header length")]
    InvalidHeaderLength,
    /// The declared total length is smaller than the header or exceeds the buffer.
    #[error("invalid IPv4 total length")]
    InvalidTotalLength,
}

/// Parse the IPv4 header and validate its length fields.
///
/// The buffer may be longer than the declared total length; callers that care
/// about trailing bytes can compare [`Ipv4Header::total_len`] with
/// [`slice::len`]. A buffer shorter than the declared total length is rejected
/// because the data plane expects one complete packet.
pub fn parse_ipv4(packet: &[u8]) -> Result<Ipv4Header, PacketParseError> {
    if packet.len() < IPV4_MIN_HEADER_LEN {
        return Err(PacketParseError::TooShort);
    }
    if packet[0] >> 4 != 4 {
        return Err(PacketParseError::NotIpv4);
    }
    let header_len = usize::from(packet[0] & 0x0f) * 4;
    if header_len < IPV4_MIN_HEADER_LEN || header_len > packet.len() {
        return Err(PacketParseError::InvalidHeaderLength);
    }
    let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
    if total_len < header_len || total_len > packet.len() {
        return Err(PacketParseError::InvalidTotalLength);
    }

    let mut source = [0u8; 4];
    source.copy_from_slice(&packet[12..16]);
    let mut destination = [0u8; 4];
    destination.copy_from_slice(&packet[16..20]);

    Ok(Ipv4Header {
        source: Ipv4Addr::from(source),
        destination: Ipv4Addr::from(destination),
        header_len,
        total_len,
        dont_fragment: u16::from_be_bytes([packet[6], packet[7]]) & 0x4000 != 0,
        protocol: packet[9],
    })
}

/// ICMPv4 "destination unreachable" message type (RFC 792).
const ICMP_DESTINATION_UNREACHABLE: u8 = 3;
/// ICMPv4 code "fragmentation needed and DF was set" (RFC 792, RFC 1191).
const ICMP_FRAGMENTATION_NEEDED: u8 = 4;
/// Bytes of the original datagram an ICMP error carries (RFC 792).
const ICMP_QUOTE_BYTES: usize = 8;
/// IPv4 protocol number for ICMP.
const IPPROTO_ICMP: u8 = 1;
/// TTL used for locally generated ICMP errors.
const ICMP_TTL: u8 = 64;

/// Build an ICMPv4 Type 3 Code 4 ("fragmentation needed") error for
/// `original`, embedding its IP header plus the first eight payload bytes
/// (RFC 792, RFC 1191).
///
/// Returns `None` when `original` is not a complete IPv4 packet or does not
/// have the "don't fragment" flag set: only DF packets need this error.
pub fn build_icmp_frag_needed(
    original: &[u8],
    icmp_source: Ipv4Addr,
    next_hop_mtu: u16,
) -> Option<Vec<u8>> {
    let header = parse_ipv4(original).ok()?;
    if !header.dont_fragment {
        return None;
    }

    let quoted = header.header_len + (header.total_len - header.header_len).min(ICMP_QUOTE_BYTES);
    let icmp_len = 8 + quoted;
    let total_len = IPV4_MIN_HEADER_LEN + icmp_len;
    let mut packet = vec![0u8; total_len];

    // Outer IPv4 header. The error itself may be fragmented (DF = 0).
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    packet[8] = ICMP_TTL;
    packet[9] = IPPROTO_ICMP;
    packet[12..16].copy_from_slice(&icmp_source.octets());
    packet[16..20].copy_from_slice(&header.source.octets());
    let header_checksum = internet_checksum(&packet[..IPV4_MIN_HEADER_LEN]);
    packet[10..12].copy_from_slice(&header_checksum.to_be_bytes());

    // ICMP header, unused/next-hop-MTU word, then the quoted original packet.
    let icmp_start = IPV4_MIN_HEADER_LEN;
    packet[icmp_start] = ICMP_DESTINATION_UNREACHABLE;
    packet[icmp_start + 1] = ICMP_FRAGMENTATION_NEEDED;
    // Bytes 4..6 stay zero (unused); RFC 1191 puts the MTU in bytes 6..8.
    packet[icmp_start + 6..icmp_start + 8].copy_from_slice(&next_hop_mtu.to_be_bytes());
    packet[icmp_start + 8..icmp_start + 8 + quoted].copy_from_slice(&original[..quoted]);
    let icmp_checksum = internet_checksum(&packet[icmp_start..]);
    packet[icmp_start + 2..icmp_start + 4].copy_from_slice(&icmp_checksum.to_be_bytes());

    Some(packet)
}

/// One's-complement Internet checksum (RFC 1071), as used by IPv4 and ICMP.
fn internet_checksum(bytes: &[u8]) -> u16 {
    let mut sum = 0u32;
    for chunk in bytes.chunks(2) {
        let word = u16::from_be_bytes([chunk[0], chunk.get(1).copied().unwrap_or(0)]);
        sum += u32::from(word);
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(total_len: u16, flags: u16, destination: Ipv4Addr) -> Vec<u8> {
        let len = usize::from(total_len);
        let mut packet = vec![0u8; len];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&total_len.to_be_bytes());
        packet[6..8].copy_from_slice(&flags.to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&[10, 77, 0, 1]);
        packet[16..20].copy_from_slice(&destination.octets());
        packet
    }

    #[test]
    fn parses_a_valid_packet() {
        let destination = Ipv4Addr::new(10, 77, 0, 2);
        let header = parse_ipv4(&build(40, 0x4000, destination)).expect("valid packet");
        assert_eq!(
            header,
            Ipv4Header {
                source: Ipv4Addr::new(10, 77, 0, 1),
                destination,
                header_len: 20,
                total_len: 40,
                dont_fragment: true,
                protocol: 17,
            }
        );
    }

    #[test]
    fn df_flag_defaults_to_false() {
        let header = parse_ipv4(&build(20, 0, Ipv4Addr::new(10, 77, 0, 2))).unwrap();
        assert!(!header.dont_fragment);
    }

    #[test]
    fn rejects_short_buffers() {
        assert_eq!(parse_ipv4(&[0u8; 19]), Err(PacketParseError::TooShort));
        assert_eq!(parse_ipv4(&[]), Err(PacketParseError::TooShort));
    }

    #[test]
    fn rejects_non_ipv4_versions() {
        let mut packet = build(20, 0, Ipv4Addr::new(10, 77, 0, 2));
        packet[0] = 0x65;
        assert_eq!(parse_ipv4(&packet), Err(PacketParseError::NotIpv4));
    }

    #[test]
    fn rejects_ihl_below_five() {
        let mut packet = build(20, 0, Ipv4Addr::new(10, 77, 0, 2));
        packet[0] = 0x44;
        assert_eq!(
            parse_ipv4(&packet),
            Err(PacketParseError::InvalidHeaderLength)
        );
    }

    #[test]
    fn rejects_ihl_past_the_buffer() {
        let mut packet = build(20, 0, Ipv4Addr::new(10, 77, 0, 2));
        packet[0] = 0x46;
        assert_eq!(
            parse_ipv4(&packet),
            Err(PacketParseError::InvalidHeaderLength)
        );
    }

    #[test]
    fn rejects_total_length_above_the_buffer() {
        let packet = build(20, 0, Ipv4Addr::new(10, 77, 0, 2));
        let mut truncated = packet.clone();
        truncated.truncate(20);
        truncated[2..4].copy_from_slice(&21u16.to_be_bytes());
        assert_eq!(
            parse_ipv4(&truncated),
            Err(PacketParseError::InvalidTotalLength)
        );
    }

    #[test]
    fn rejects_total_length_below_the_header() {
        let mut packet = build(20, 0, Ipv4Addr::new(10, 77, 0, 2));
        packet[2..4].copy_from_slice(&19u16.to_be_bytes());
        assert_eq!(
            parse_ipv4(&packet),
            Err(PacketParseError::InvalidTotalLength)
        );
    }

    fn original_with_payload(payload_len: usize, flags: u16) -> Vec<u8> {
        let total_len = 20 + payload_len;
        let mut packet = vec![0u8; total_len];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
        packet[6..8].copy_from_slice(&flags.to_be_bytes());
        packet[8] = 64;
        packet[9] = 17;
        packet[12..16].copy_from_slice(&[10, 77, 0, 1]);
        packet[16..20].copy_from_slice(&[10, 77, 0, 2]);
        for (index, byte) in packet[20..].iter_mut().enumerate() {
            *byte = index as u8 + 1;
        }
        packet
    }

    /// A one's-complement checksum is valid when summing the covered bytes
    /// (checksum field included) yields `0xffff`.
    fn checksum_is_valid(bytes: &[u8]) -> bool {
        let mut sum = 0u32;
        for chunk in bytes.chunks(2) {
            let word = u16::from_be_bytes([chunk[0], chunk.get(1).copied().unwrap_or(0)]);
            sum += u32::from(word);
        }
        while sum > 0xffff {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        sum == 0xffff
    }

    #[test]
    fn frag_needed_builds_a_checked_icmp_message() {
        let original = original_with_payload(16, 0x4000);
        let icmp_source = Ipv4Addr::new(10, 77, 0, 1);

        let packet =
            build_icmp_frag_needed(&original, icmp_source, 1000).expect("DF packet yields ICMP");

        assert_eq!(packet[0], 0x45, "outer header is IPv4/IHL 5");
        assert_eq!(packet[9], 1, "outer protocol is ICMP");
        assert_eq!(&packet[12..16], &icmp_source.octets(), "ICMP source");
        assert_eq!(
            &packet[16..20],
            &original[12..16],
            "ICMP destination is the original source"
        );
        let total_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
        assert_eq!(total_len, packet.len(), "outer total length matches");
        assert_eq!(total_len, 20 + 8 + 20 + 8, "header plus first 8 bytes");

        let icmp = &packet[20..];
        assert_eq!(icmp[0], 3, "type is destination unreachable");
        assert_eq!(icmp[1], 4, "code is fragmentation needed");
        assert_eq!(
            u16::from_be_bytes([icmp[4], icmp[5]]),
            0,
            "first 16 bits are unused"
        );
        assert_eq!(
            u16::from_be_bytes([icmp[6], icmp[7]]),
            1000,
            "next-hop MTU is encoded"
        );
        assert_eq!(&icmp[8..], &original[..28], "original header and 8 bytes");
        assert!(checksum_is_valid(icmp), "ICMP checksum is invalid");
        assert!(
            checksum_is_valid(&packet[..20]),
            "outer IPv4 checksum is invalid"
        );
    }

    #[test]
    fn frag_needed_is_none_without_df() {
        let original = original_with_payload(16, 0);
        assert!(build_icmp_frag_needed(&original, Ipv4Addr::new(10, 77, 0, 1), 1000).is_none());
    }

    #[test]
    fn frag_needed_truncates_the_embedded_packet_to_eight_bytes() {
        let original = original_with_payload(4, 0x4000);
        let packet =
            build_icmp_frag_needed(&original, Ipv4Addr::new(10, 77, 0, 1), 576).expect("ICMP");

        let icmp = &packet[20..];
        assert_eq!(
            icmp.len(),
            8 + 20 + 4,
            "only the available payload is copied"
        );
        assert_eq!(&icmp[8..], &original, "short payload is copied whole");
        assert!(checksum_is_valid(icmp), "odd-length checksum is invalid");
    }

    #[test]
    fn frag_needed_is_none_for_non_ipv4_input() {
        let garbage = vec![0u8; 40];
        assert!(build_icmp_frag_needed(&garbage, Ipv4Addr::new(10, 77, 0, 1), 1000).is_none());
    }
}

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
}

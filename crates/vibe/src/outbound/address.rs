//! Which addresses an outbound call never connects to, and the decision on
//! the addresses a name resolved to (blackbox/CONTRACT.md, "Outbound calls:
//! Who may call what"): loopback, private, link-local, the shared range,
//! `0.0.0.0/8` and `::`, multicast and reserved, the ranges for documentation
//! and benchmarks, and an IPv6 address that carries an IPv4 one, judged by
//! the address it carries. The operator of the machine may open some of them
//! ([`PrivateRanges`]); nothing else opens any.
//!
//! The decision is on **all** the addresses of a name: one that is never
//! called, and not opened, refuses the call, even when another of its
//! addresses is public. What is connected to afterwards is one of the
//! addresses that were checked, never the name again.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::PrivateRanges;

/// The most addresses of one name that are looked at.
pub const MOST_ADDRESSES: usize = 16;

/// One range the platform never calls: the address and how many leading
/// bits are fixed, and what it is. The names and the registries are from
/// knowledge of IANA's IPv4 and IPv6 special-purpose address registries,
/// not fetched; a range that is in neither (the site-local range, the old
/// 6to4 relay) is named for the RFC that made it.
struct Never<A> {
    base: A,
    prefix: u32,
    /// What the range is: for the reader of this table, never printed.
    #[expect(dead_code, reason = "the table's own documentation, read by people")]
    name: &'static str,
}

const fn v4(a: u8, b: u8, c: u8, d: u8, prefix: u32, name: &'static str) -> Never<u32> {
    Never {
        base: Ipv4Addr::new(a, b, c, d).to_bits(),
        prefix,
        name,
    }
}

const fn v6(address: Ipv6Addr, prefix: u32, name: &'static str) -> Never<u128> {
    Never {
        base: address.to_bits(),
        prefix,
        name,
    }
}

/// The IPv4 ranges never called (IANA IPv4 Special-Purpose Address
/// Registry, RFC 6890 and its updates; "from knowledge, not fetched"), and
/// all of 224.0.0.0/3: multicast (IANA IPv4 Multicast Address Space
/// Registry), the reserved class E and the limited broadcast address.
const NEVER_V4: &[Never<u32>] = &[
    v4(0, 0, 0, 0, 8, "this network (RFC 791)"),
    v4(10, 0, 0, 0, 8, "private use (RFC 1918)"),
    v4(100, 64, 0, 0, 10, "shared address space (RFC 6598)"),
    v4(127, 0, 0, 0, 8, "loopback (RFC 1122)"),
    v4(169, 254, 0, 0, 16, "link local (RFC 3927)"),
    v4(172, 16, 0, 0, 12, "private use (RFC 1918)"),
    v4(192, 0, 0, 0, 24, "IETF protocol assignments (RFC 6890)"),
    v4(192, 0, 2, 0, 24, "documentation TEST-NET-1 (RFC 5737)"),
    v4(
        192,
        88,
        99,
        0,
        24,
        "6to4 relay anycast, deprecated (RFC 7526)",
    ),
    v4(192, 168, 0, 0, 16, "private use (RFC 1918)"),
    v4(198, 18, 0, 0, 15, "benchmarking (RFC 2544)"),
    v4(198, 51, 100, 0, 24, "documentation TEST-NET-2 (RFC 5737)"),
    v4(203, 0, 113, 0, 24, "documentation TEST-NET-3 (RFC 5737)"),
    v4(
        224,
        0,
        0,
        0,
        3,
        "multicast, reserved and broadcast (RFC 1112)",
    ),
];

/// The IPv6 ranges never called, judged whole (IANA IPv6 Special-Purpose
/// Address Registry, RFC 6890 and its updates; "from knowledge, not
/// fetched"); the forms that carry an IPv4 address are judged by it first
/// ([`carried`]). `::1` and `::` are in `::/96`, which carries `0.0.0.x`.
const NEVER_V6: &[Never<u128>] = &[
    v6(
        Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0),
        7,
        "unique local (RFC 4193)",
    ),
    v6(
        Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0),
        10,
        "link local (RFC 4291)",
    ),
    v6(
        Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0),
        10,
        "site local, deprecated (RFC 3879)",
    ),
    v6(
        Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0),
        8,
        "multicast (RFC 4291)",
    ),
    v6(
        Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0),
        32,
        "documentation (RFC 3849)",
    ),
    v6(
        Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0),
        32,
        "Teredo (RFC 4380)",
    ),
    v6(
        Ipv6Addr::new(0x64, 0xff9b, 1, 0, 0, 0, 0, 0),
        48,
        "local-use IPv4/IPv6 translation (RFC 8215)",
    ),
    v6(
        Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0, 0),
        96,
        "IPv4-translated, deprecated (RFC 2765)",
    ),
];

/// Whether `address` is within `range`: its leading `prefix` bits are the
/// range's. A prefix of 0 would shift by the whole width, which is a mask
/// of nothing.
fn within_v4(range: &Never<u32>, address: u32) -> bool {
    let mask = u32::MAX.checked_shl(32 - range.prefix).unwrap_or(0);
    address & mask == range.base & mask
}

fn within_v6(range: &Never<u128>, address: u128) -> bool {
    let mask = u128::MAX.checked_shl(128 - range.prefix).unwrap_or(0);
    address & mask == range.base & mask
}

/// The IPv4 address an IPv6 address carries, when it is of one of the forms
/// that carry one: `::ffff:0:0/96` (mapped), `::/96` (compatible),
/// `64:ff9b::/96` (the well-known NAT64 prefix) and `2002::/16` (6to4).
pub fn carried(address: Ipv6Addr) -> Option<Ipv4Addr> {
    if let Some(mapped) = address.to_ipv4_mapped() {
        return Some(mapped);
    }
    let bits = u128::from(address);
    let low = |n: u128| {
        u32::try_from(n & u128::from(u32::MAX))
            .ok()
            .map(Ipv4Addr::from)
    };
    // `::/96` and `64:ff9b::/96`: the low 32 bits.
    if bits >> 32 == 0 || bits >> 32 == 0x0064_ff9b_u128 << 64 {
        return low(bits);
    }
    // `2002::/16`: the 32 bits after the prefix.
    if bits >> 112 == 0x2002 {
        return low(bits >> 80);
    }
    None
}

/// Whether the platform never calls this IPv4 address.
fn never_v4(address: Ipv4Addr) -> bool {
    let address = u32::from(address);
    NEVER_V4.iter().any(|range| within_v4(range, address))
}

/// Whether the platform never calls this address, whatever the list says
/// (the operator's own ranges are asked separately).
pub fn never_called(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => never_v4(v4),
        IpAddr::V6(v6) => match carried(v6) {
            Some(v4) => never_v4(v4),
            None => {
                let bits = u128::from(v6);
                NEVER_V6.iter().any(|range| within_v6(range, bits))
            }
        },
    }
}

/// Whether the operator opened `address`: as it is written, or by the IPv4
/// address it carries.
fn opened(address: IpAddr, private: &PrivateRanges) -> bool {
    if private.contains(address) {
        return true;
    }
    match address {
        IpAddr::V6(v6) => carried(v6).is_some_and(|v4| private.contains(IpAddr::V4(v4))),
        IpAddr::V4(_) => false,
    }
}

/// Whether the call is refused `address-not-allowed` for these addresses:
/// at least one of them is never called and was not opened by the operator.
/// No address at all refuses too (nothing is checked, so nothing is called).
pub fn refuses(addresses: &[IpAddr], private: &PrivateRanges) -> bool {
    addresses.is_empty()
        || addresses
            .iter()
            .any(|address| never_called(*address) && !opened(*address, private))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap_or_else(|e| panic!("{text:?}: {e}"))
    }

    fn ranges(values: &[&str]) -> PrivateRanges {
        let values: Vec<String> = values.iter().map(|v| (*v).to_owned()).collect();
        PrivateRanges::parse(&values).unwrap_or_else(|e| panic!("{values:?}: {e}"))
    }

    /// The ranges the platform never calls (from knowledge of IANA's
    /// IPv4 and IPv6 special-purpose registries, not fetched), written out
    /// here as the oracle the table in the code is held against.
    const REFUSED_RANGES: &[&str] = &[
        "0.0.0.0/8",
        "10.0.0.0/8",
        "100.64.0.0/10",
        "127.0.0.0/8",
        "169.254.0.0/16",
        "172.16.0.0/12",
        "192.0.0.0/24",
        "192.0.2.0/24",
        "192.88.99.0/24",
        "192.168.0.0/16",
        "198.18.0.0/15",
        "198.51.100.0/24",
        "203.0.113.0/24",
        "224.0.0.0/3",
        "fc00::/7",
        "fe80::/10",
        "fec0::/10",
        "ff00::/8",
        "2001:db8::/32",
        "2001::/32",
        "64:ff9b:1::/48",
        "::ffff:0:0:0/96",
    ];

    /// The IPv4 address a form that carries one carries, worked out here
    /// from the bits (the oracle's own, not the code's).
    fn carried_by_bits(address: Ipv6Addr) -> Option<Ipv4Addr> {
        let bits = u128::from(address);
        let low = |n: u128| Ipv4Addr::from(u32::try_from(n & 0xffff_ffff).unwrap_or(0));
        if bits >> 32 == 0 || bits >> 32 == 0xffff {
            return Some(low(bits));
        }
        if bits >> 32 == 0x64_ff9b_0000_0000_0000_0000 {
            return Some(low(bits));
        }
        if bits >> 112 == 0x2002 {
            return Some(Ipv4Addr::from(
                u32::try_from((bits >> 80) & 0xffff_ffff).unwrap_or(0),
            ));
        }
        None
    }

    fn oracle(address: IpAddr) -> bool {
        // `PrivateRanges` holds at most 16: one list a family.
        let of = |v6: bool| {
            let list: Vec<String> = REFUSED_RANGES
                .iter()
                .filter(|r| r.contains(':') == v6)
                .map(|r| (*r).to_owned())
                .collect();
            PrivateRanges::parse(&list).expect("the oracle's ranges parse")
        };
        match address {
            IpAddr::V6(v6) => match carried_by_bits(v6) {
                Some(v4) => of(false).contains(IpAddr::V4(v4)),
                None => of(true).contains(address),
            },
            IpAddr::V4(_) => of(false).contains(address),
        }
    }

    // For each range: its first and last address, and the address just
    // below and just above, are refused as the oracle says.
    #[test]
    fn each_range_refuses_its_edges_and_nothing_just_outside() {
        for range in REFUSED_RANGES {
            let (base, prefix) = range.split_once('/').expect("a range");
            let prefix: u32 = prefix.parse().expect("a prefix");
            let probes: Vec<IpAddr> = match ip(base) {
                IpAddr::V4(base) => {
                    let first = u32::from(base);
                    let last = first | (u32::MAX >> prefix);
                    [
                        Some(first),
                        Some(last),
                        first.checked_sub(1),
                        last.checked_add(1),
                    ]
                    .into_iter()
                    .flatten()
                    .map(|n| IpAddr::V4(Ipv4Addr::from(n)))
                    .collect()
                }
                IpAddr::V6(base) => {
                    let first = u128::from(base);
                    let host_bits = if prefix == 0 {
                        u128::MAX
                    } else {
                        u128::MAX >> prefix
                    };
                    let last = first | host_bits;
                    [
                        Some(first),
                        Some(last),
                        first.checked_sub(1),
                        last.checked_add(1),
                    ]
                    .into_iter()
                    .flatten()
                    .map(|n| IpAddr::V6(Ipv6Addr::from(n)))
                    .collect()
                }
            };
            for probe in probes {
                assert_eq!(never_called(probe), oracle(probe), "{probe} near {range}");
            }
        }
    }

    // The forms that carry an IPv4 address are refused exactly when the
    // address they carry is, around the edges of each form.
    #[test]
    fn the_forms_that_carry_an_address_are_judged_by_it_and_their_edges_are_exact() {
        for text in [
            "::",
            "::1",
            "::8.8.8.8",
            "::10.0.0.1",
            "::ffff:8.8.8.8",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "64:ff9b::8.8.8.8",
            "64:ff9b::10.0.0.1",
            "63:ff9b::a00:1",
            "65:ff9b::a00:1",
            "64:ff9a::a00:1",
            "64:ff9c::a00:1",
            "2002:808:808::",
            "2002:a00:1::",
            "2002:7f00:1::",
            "2001:ffff::1",
            "2003::1",
            "2002:ffff:ffff:ffff::",
            "::1:0:8.8.8.8",
            "1::",
            "0:1::8.8.8.8",
            "64:ff9b::1:0:0",
            "64:ff9b:0:1::1",
        ] {
            assert_eq!(never_called(ip(text)), oracle(ip(text)), "{text}");
        }
    }

    #[test]
    fn every_kind_the_contract_names_is_never_called() {
        for text in [
            "127.0.0.1",
            "127.255.255.254",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.255.255",
            "169.254.169.254",
            "169.254.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "0.0.0.0",
            "0.1.2.3",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "192.0.0.8",
            "192.0.2.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.7",
            "::1",
            "::",
            "fc00::1",
            "fd12:3456:789a::1",
            "fe80::1",
            "febf::1",
            "ff02::1",
            "2001:db8::7",
            "2001:db8:ffff::1",
            "::ffff:7f00:1",
            "::ffff:a00:1",
            "::ffff:a9fe:a9fe",
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "2002:7f00:1::",
            "2002:a9fe:a9fe::",
            "::ffff:0:7f00:1",
            "::ffff:0:8.8.8.8",
            "64:ff9b:1::7f00:1",
            "64:ff9b:1:ffff::1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "fec0::1",
            "feff::1",
            "192.88.99.1",
        ] {
            assert!(never_called(ip(text)), "{text} is never called");
        }
    }

    #[test]
    fn a_public_address_is_called_and_the_edges_of_the_ranges_are_exact() {
        for text in [
            "8.8.8.8",
            "93.184.216.34",
            "172.15.255.255",
            "172.32.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "192.0.1.1",
            "192.0.3.1",
            "198.17.255.255",
            "198.20.0.0",
            "198.51.99.1",
            "198.51.101.1",
            "203.0.112.1",
            "203.0.114.1",
            "223.255.255.255",
            "2606:4700::1111",
            "2001:db9::1",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002:808:808::",
            "fbff::1",
            "2001:1::1",
            "64:ff9b:2::1",
            "::ffff:1:0:0",
        ] {
            assert!(!never_called(ip(text)), "{text} may be called");
        }
    }

    #[test]
    fn the_forms_that_carry_an_ipv4_address_say_which_one() {
        let v6 = |text: &str| match ip(text) {
            IpAddr::V6(v6) => v6,
            IpAddr::V4(_) => panic!("{text} is not IPv6"),
        };
        assert_eq!(
            carried(v6("::ffff:10.9.0.5")),
            Some(Ipv4Addr::new(10, 9, 0, 5))
        );
        assert_eq!(carried(v6("::10.9.0.5")), Some(Ipv4Addr::new(10, 9, 0, 5)));
        assert_eq!(
            carried(v6("64:ff9b::10.9.0.5")),
            Some(Ipv4Addr::new(10, 9, 0, 5))
        );
        assert_eq!(
            carried(v6("2002:a09:5::")),
            Some(Ipv4Addr::new(10, 9, 0, 5))
        );
        assert_eq!(carried(v6("2606:4700::1111")), None);
        assert_eq!(carried(v6("64:ff9b:1::1")), None);
        assert_eq!(carried(v6("::1:0:0:0:ffff:1")), None);
    }

    #[test]
    fn one_address_never_called_among_the_name_s_answers_refuses_the_call() {
        let none = PrivateRanges::none();
        assert!(!refuses(&[ip("8.8.8.8"), ip("2606:4700::1111")], &none));
        assert!(refuses(&[ip("8.8.8.8"), ip("10.0.0.1")], &none));
        assert!(refuses(&[ip("2606:4700::1111"), ip("::1")], &none));
        assert!(refuses(&[], &none), "no address, nothing to connect to");
    }

    #[test]
    fn the_operator_opens_what_it_names_and_only_when_every_address_is_open_or_public() {
        let open = ranges(&["127.0.0.1/32", "::1/128"]);
        assert!(!refuses(&[ip("::1"), ip("127.0.0.1")], &open));
        assert!(refuses(&[ip("127.0.0.2")], &open));
        assert!(refuses(&[ip("127.0.0.1"), ip("10.0.0.1")], &open));
        // An IPv4 range opens the IPv6 forms that carry one of its
        // addresses, and nothing else.
        let gateway = ranges(&["10.9.0.0/24"]);
        assert!(!refuses(&[ip("::ffff:10.9.0.5")], &gateway));
        assert!(!refuses(&[ip("64:ff9b::10.9.0.5")], &gateway));
        assert!(!refuses(&[ip("2002:a09:5::")], &gateway));
        assert!(refuses(&[ip("::ffff:10.9.1.5")], &gateway));
        assert!(refuses(&[ip("64:ff9b::10.9.1.5")], &gateway));
        assert!(refuses(&[ip("2002:a09:105::")], &gateway));
        assert!(refuses(&[ip("10.9.1.5")], &gateway));
    }

    #[test]
    fn the_forms_judged_whole_are_opened_by_a_range_of_their_own_form_only() {
        // `::ffff:127.0.0.1` is judged by the IPv4 address it carries.
        assert!(!refuses(
            &[ip("::ffff:127.0.0.1")],
            &ranges(&["127.0.0.1/32"])
        ));
        let wide = ranges(&["0.0.0.0/0"]);
        for text in ["::ffff:0:7f00:1", "64:ff9b:1::7f00:1", "2001::1", "fec0::1"] {
            assert!(refuses(&[ip(text)], &wide), "{text} is not opened by IPv4");
        }
        assert!(!refuses(&[ip("2001::1")], &ranges(&["2001::/32"])));
        assert!(!refuses(&[ip("fec0::1")], &ranges(&["fec0::/10"])));
        assert!(!refuses(&[ip("192.88.99.1")], &ranges(&["192.88.99.0/24"])));
        assert!(refuses(&[ip("2001::1")], &ranges(&["fec0::/10"])));
    }
}

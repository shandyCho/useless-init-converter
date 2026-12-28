//! IPAddressAllow= / IPAddressDeny=: the prefixes and their programs.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prefix {
    V4([u8; 4], u8),
    V6([u8; 16], u8),
}

pub(super) fn mask_bytes<const N: usize>(len: u8) -> [u8; N] {
    let mut m = [0u8; N];
    for (i, b) in m.iter_mut().enumerate() {
        let bits = (len as usize).saturating_sub(i * 8).min(8);
        *b = !(0xffu16 >> bits) as u8;
    }
    m
}

impl Prefix {
    /// Host bits cleared.
    fn new_v4(addr: Ipv4Addr, len: u8) -> Prefix {
        let m = mask_bytes::<4>(len);
        let mut a = addr.octets();
        a.iter_mut().zip(m).for_each(|(b, m)| *b &= m);
        Prefix::V4(a, len)
    }

    fn new_v6(addr: Ipv6Addr, len: u8) -> Prefix {
        let m = mask_bytes::<16>(len);
        let mut a = addr.octets();
        a.iter_mut().zip(m).for_each(|(b, m)| *b &= m);
        Prefix::V6(a, len)
    }
}

/// Address list words: an address with an optional /prefix length, or one of
/// systemd's names (any, localhost, link-local, multicast).
pub fn parse_prefixes(words: &[String], key: &str, msgs: &mut Vec<String>) -> Vec<Prefix> {
    let mut out = Vec::new();
    for w in words {
        let named: &[(&str, u8)] = match w.as_str() {
            "any" => &[("0.0.0.0", 0), ("::", 0)],
            "localhost" => &[("127.0.0.0", 8), ("::1", 128)],
            "link-local" => &[("169.254.0.0", 16), ("fe80::", 64)],
            "multicast" => &[("224.0.0.0", 4), ("ff00::", 8)],
            _ => &[],
        };
        if !named.is_empty() {
            for (a, len) in named {
                out.push(match a.parse::<Ipv4Addr>() {
                    Ok(v4) => Prefix::new_v4(v4, *len),
                    Err(_) => Prefix::new_v6(a.parse().expect("built-in address"), *len),
                });
            }
            continue;
        }
        let (addr, len) = match w.split_once('/') {
            Some((a, l)) => (a, l.parse::<u8>().ok()),
            None => (w.as_str(), None),
        };
        let p = if let Ok(v4) = addr.parse::<Ipv4Addr>() {
            len.unwrap_or(32)
                .le(&32)
                .then(|| Prefix::new_v4(v4, len.unwrap_or(32)))
        } else if let Ok(v6) = addr.parse::<Ipv6Addr>() {
            len.unwrap_or(128)
                .le(&128)
                .then(|| Prefix::new_v6(v6, len.unwrap_or(128)))
        } else {
            None
        };
        match p {
            Some(p) if w.contains('/') == len.is_some() => {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
            _ => msgs.push(format!("{key}={w}: not an address prefix, ignored")),
        }
    }
    out
}

/// systemd's rule: a packet whose address (the source on ingress, the
/// destination on egress) is on the allow list passes; otherwise one on the
/// deny list is dropped; everything else passes. The context is __sk_buff;
/// skb->data points at the network header.
pub fn firewall_program(
    allow: &[Prefix],
    deny: &[Prefix],
    ingress: bool,
) -> Result<Vec<Insn>, String> {
    let mut a = Asm::default();
    let accept = a.label();
    let drop = a.label();
    let has_deny_v4 = deny.iter().any(|p| matches!(p, Prefix::V4(..)));
    let has_deny_v6 = deny.iter().any(|p| matches!(p, Prefix::V6(..)));
    let v4 = a.label();
    let v6 = a.label();
    a.op(ALU64_MOV_X, 6, 1, 0, 0); // r6 = skb
    a.op(LDX_MEM_W, 2, 6, 16, 0); // r2 = skb->protocol (__be16)
    if has_deny_v4 {
        a.jump(JMP_JEQ_K, 2, 0x0800u16.to_be() as i32, v4);
    }
    if has_deny_v6 {
        a.jump(JMP_JEQ_K, 2, 0x86ddu16.to_be() as i32, v6);
    }
    a.jump(JMP_JA, 0, 0, accept);

    // Address bytes go to the stack at r10-16 (bpf_skb_load_bytes), then are
    // compared a 32-bit word at a time, masked, in network byte order.
    let family = |a: &mut Asm, label: usize, offset: i32, len: i32, want_v4: bool| {
        a.bind(label);
        a.op(ALU64_MOV_X, 1, 6, 0, 0);
        a.op(ALU64_MOV_K, 2, 0, 0, offset);
        a.op(ALU64_MOV_X, 3, 10, 0, 0);
        a.op(ALU64_ADD_K, 3, 0, 0, -16);
        a.op(ALU64_MOV_K, 4, 0, 0, len);
        a.op(JMP_CALL, 0, 0, 0, FUNC_SKB_LOAD_BYTES);
        a.jump(JMP_JNE_K, 0, 0, accept); // short packet
                                         // A /0 prefix matches every address, so it ends the family: the
                                         // verifier refuses unreachable instructions after it.
        for (list, target) in [(allow, accept), (deny, drop)] {
            for p in list {
                let (addr, plen): (&[u8], u8) = match p {
                    Prefix::V4(b, l) if want_v4 => (b, *l),
                    Prefix::V6(b, l) if !want_v4 => (b, *l),
                    _ => continue,
                };
                if plen == 0 {
                    a.jump(JMP_JA, 0, 0, target);
                    return;
                }
                let mask: Vec<u8> = if want_v4 {
                    mask_bytes::<4>(plen).to_vec()
                } else {
                    mask_bytes::<16>(plen).to_vec()
                };
                let next = a.label();
                for w in 0..addr.len() / 4 {
                    let m = u32::from_ne_bytes(mask[w * 4..w * 4 + 4].try_into().unwrap());
                    if m == 0 {
                        continue;
                    }
                    let v = u32::from_ne_bytes(addr[w * 4..w * 4 + 4].try_into().unwrap());
                    a.op(LDX_MEM_W, 1, 10, -16 + 4 * w as i16, 0);
                    if m != u32::MAX {
                        a.op(ALU_AND_K, 1, 0, 0, m as i32);
                    }
                    a.jump(JMP32_JNE_K, 1, v as i32, next);
                }
                a.jump(JMP_JA, 0, 0, target);
                a.bind(next);
            }
        }
        a.jump(JMP_JA, 0, 0, accept);
    };
    // IPv4: saddr at 12, daddr at 16. IPv6: saddr at 8, daddr at 24.
    if has_deny_v4 {
        family(&mut a, v4, if ingress { 12 } else { 16 }, 4, true);
    } else {
        a.bind(v4);
    }
    if has_deny_v6 {
        family(&mut a, v6, if ingress { 8 } else { 24 }, 16, false);
    } else {
        a.bind(v6);
    }
    // Nothing jumps to it when an allow-all prefix shadows the deny list.
    if a.fixups.iter().any(|&(_, l)| l == drop) {
        a.bind(drop);
        a.ret(0);
    }
    a.bind(accept);
    a.ret(1);
    a.finish()
}

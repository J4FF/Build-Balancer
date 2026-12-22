// near -- a way between two machines of one network that does not go through the relay
//
//   Near             what a Relay asks before the relay itself (Relay::with_near): blobs, and the
//                    messages of channels.  Whatever it does not take or does not have goes the
//                    usual way, so the code above a Relay is the same for both.
//   lan_addrs()      this machine's addresses other machines of its networks reach it by
//   usable(ip)       whether an address is one of a private network
//   main_identity    how the main machine shows a worker's server who it is
//
// A worker whose owner switched it on (bb-worker config --direct yes) runs a small server on its
// private addresses and tells the main machine about it in its sealed status
// (WorkerStatus::lan, direct_port, direct_fp).  Both sides prove who they are in the TLS
// handshake: the worker by the certificate it told, the main machine by a key that comes out of
// the key the two share since they paired.  What travels is sealed as it is at the relay.
//
// Private addresses are those of RFC 1918, IPv4 link-local, IPv6 unique local -- and
// 100.64.0.0/10, which nobody routes on the internet: Tailscale and its like give their machines
// addresses there, and a way through such a network is what somebody who set it up wants.
// IPv6 link-local is left out: such an address means nothing without the name the other machine
// has for its own network card, and a network that has them has IPv4 or unique local ones, too.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crypto::ed25519::Keypair;
use netio::tls::Identity;
use netio::x509::CertBuilder;
use plat::net::IpAddr;

use crate::client::RelayResult;

/// messages of a channel: number and sealed bytes
pub type Messages = Vec<(u64, Vec<u8>)>;

/// What is nearer than the relay.  Nothing here fails: what it cannot do, the relay does.
pub trait Near: Send + Sync {
    /// the same with a connection of its own (Relay::fork)
    fn fork(&self) -> Box<dyn Near>;
    /// Which of these blobs do not need to be sent.  None: ask the relay.
    fn has(&self, ids: &[[u8; 32]]) -> Option<Vec<bool>>;
    /// Keep the blobs of a pack (client::pack_add) -> whether it does.  None: it keeps none, and
    /// has() did not say what is missing either.
    fn put(&self, pack: &[u8]) -> Option<bool>;
    /// Hand those of the blobs that are here to `on`; the others are asked for at the relay.
    fn get(&self, ids: &[[u8; 32]], on: &mut dyn FnMut(&[u8; 32], &[u8]));
    /// Add a message to a channel -> its number.  None: it goes to the relay.
    fn append(&self, channel: &str, body: &[u8]) -> Option<RelayResult<u64>>;
    /// The messages after number `after`, waiting up to `wait` seconds.  None: ask the relay.
    fn read(&self, channel: &str, after: u64, wait: u32) -> Option<RelayResult<Messages>>;
    /// this side is about to read a channel: what comes for it from now on waits here
    fn open(&self, channel: &str);
    /// forget a channel's messages (the relay is told as well)
    fn delete(&self, channel: &str);
    /// whether it was there and is no more: the relay does everything now
    fn broken(&self) -> bool;
}

/// the port a worker listens on when its owner names none; one that is taken is passed over
pub const PORT: u16 = 7701;
pub const PORTS: u16 = 9;
/// the numbers of messages that did not come through the relay start here, so that nobody takes
/// one for the number of a message at the relay
pub const SEQ: u64 = 1 << 62;

/// For the tests on one machine (tools/smoke.d/direct.sh): the loopback address counts as a
/// network, and is the only one a worker listens on.
fn loopback() -> bool {
    plat::env("BB_DIRECT_LOOPBACK").is_some_and(|v| v == "1")
}

/// whether an address belongs to a private network (the head of this file)
pub fn usable(ip: &IpAddr) -> bool {
    let ip = ip.mapped_v4().unwrap_or(*ip);
    match ip {
        ip if ip.is_loopback() => loopback(),
        IpAddr::V4([10, ..]) | IpAddr::V4([192, 168, ..]) | IpAddr::V4([169, 254, ..]) => true,
        IpAddr::V4([172, b, ..]) => (16..32).contains(&b),
        IpAddr::V4([100, b, ..]) => (64..128).contains(&b),
        IpAddr::V4(_) => false,
        IpAddr::V6(a) => a[0] & 0xfe == 0xfc,
    }
}

/// this machine's private addresses, IPv4 first (eight at most: a machine with more has them for
/// its containers)
pub fn lan_addrs() -> Vec<IpAddr> {
    if loopback() {
        return alloc::vec![IpAddr::LOCALHOST_V4];
    }
    let mut all: Vec<IpAddr> = plat::net::local_addrs().iter().map(|a| a.ip).filter(|ip| usable(ip) && !ip.is_loopback()).collect();
    all.sort();
    all.dedup();
    all.truncate(8);
    all
}

/// Whether two addresses look like machines of one home or office network: the same first three
/// parts.  (The system does not say how large its networks are.  Only for a hint: a way that is
/// offered is tried whatever this says.)
pub fn neighbours(a: &IpAddr, b: &IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a[..3] == b[..3] && a[0] != 169,
        _ => false,
    }
}

/// the key the main machine signs in with at a paired worker's server
fn main_key(pair: &[u8; 32]) -> Keypair {
    let mut seed = [0u8; 32];
    crypto::hkdf_sha256(b"build-balancer/direct/v1", pair, b"main machine", &mut seed);
    Keypair::from_seed(&seed)
}

/// its public half: what the worker's server lets in, and nobody else
pub fn main_public(pair: &[u8; 32]) -> [u8; 32] {
    main_key(pair).public
}

/// the main machine's side of the handshake
pub fn main_identity(pair: &[u8; 32]) -> Identity {
    certificate(main_key(pair), "main machine")
}

/// A certificate for a key.  Nobody checks its names or dates: the main machine pins the
/// worker's certificate, the worker looks at the main machine's key.
pub fn certificate(key: Keypair, cn: &str) -> Identity {
    let t = crate::util::now();
    let der = CertBuilder {
        serial: plat::random_bytes(),
        cn: String::from(cn),
        org: String::from(crate::PRODUCT),
        not_before: t - 86_400,
        not_after: t + 30 * 365 * 86_400,
        public_key: key.public,
        server_auth: true,
        client_auth: true,
        ..CertBuilder::default()
    }
    .sign(None, &key);
    Identity { chain: alloc::vec![der], key }
}

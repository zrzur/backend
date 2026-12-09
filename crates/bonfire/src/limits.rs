//! Caps on gateway sockets. The numbers are `features.advanced.gateway_max_*`
//! in the configuration; 0 means no limit.
//!
//! * Before a socket has sent its session token it costs a task and a buffer
//!   and proves nothing: the number of those is capped for the whole process
//!   and for each address ([`PreAuthPermit`]).
//! * After it, every socket holds a Redis subscriber, so the sockets of one
//!   login (or one bot) are capped ([`LoginSlot`]).
//!
//! Both are per bonfire process, and a place is given back when its permit
//! or slot is dropped.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Default)]
struct PreAuthCounts {
    total: usize,
    per_address: HashMap<IpAddr, usize>,
}

/// Counts the sockets that have not yet authenticated
#[derive(Clone, Default)]
pub struct PreAuthGate(Arc<Mutex<PreAuthCounts>>);

/// The place of one socket that has not yet authenticated
pub struct PreAuthPermit {
    gate: PreAuthGate,
    address: IpAddr,
}

/// The gate of this process
pub fn pre_auth_gate() -> &'static PreAuthGate {
    static GATE: LazyLock<PreAuthGate> = LazyLock::new(Default::default);
    &GATE
}

impl PreAuthGate {
    /// Take a place for a new socket from `address`, or `None` when the
    /// process or the address is full
    pub fn admit(&self, address: IpAddr, max_total: usize, max_per_address: usize) -> Option<PreAuthPermit> {
        // an IPv4 address written as IPv6 is one address
        let address = address.to_canonical();
        let mut counts = lock(&self.0);
        let theirs = counts.per_address.get(&address).copied().unwrap_or(0);
        if (max_total != 0 && counts.total >= max_total)
            || (max_per_address != 0 && theirs >= max_per_address)
        {
            return None;
        }
        counts.total += 1;
        counts.per_address.insert(address, theirs + 1);
        Some(PreAuthPermit {
            gate: self.clone(),
            address,
        })
    }
}

impl Drop for PreAuthPermit {
    fn drop(&mut self) {
        let mut counts = lock(&self.gate.0);
        counts.total = counts.total.saturating_sub(1);
        if let Some(count) = counts.per_address.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                counts.per_address.remove(&self.address);
            }
        }
    }
}

/// Counts the open sockets of each login
#[derive(Clone, Default)]
pub struct LoginSlots(Arc<Mutex<HashMap<String, usize>>>);

/// The place of one authenticated socket of a login
pub struct LoginSlot {
    slots: LoginSlots,
    key: String,
}

/// The slots of this process
pub fn login_slots() -> &'static LoginSlots {
    static SLOTS: LazyLock<LoginSlots> = LazyLock::new(Default::default);
    &SLOTS
}

impl LoginSlots {
    /// Take a place for a socket of `key` (the login's session, or the bot's
    /// id), or `None` when it already holds `max`
    pub fn take(&self, key: &str, max: usize) -> Option<LoginSlot> {
        let mut logins = lock(&self.0);
        let open = logins.get(key).copied().unwrap_or(0);
        if max != 0 && open >= max {
            return None;
        }
        logins.insert(key.to_string(), open + 1);
        Some(LoginSlot {
            slots: self.clone(),
            key: key.to_string(),
        })
    }
}

impl Drop for LoginSlot {
    fn drop(&mut self) {
        let mut logins = lock(&self.slots.0);
        if let Some(count) = logins.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                logins.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(last: u8) -> IpAddr {
        IpAddr::from([198, 51, 100, last])
    }

    #[test]
    fn an_address_that_is_full_is_refused_and_freed_again() {
        let gate = PreAuthGate::default();
        let held: Vec<_> = (0..3).map(|_| gate.admit(address(1), 0, 3).expect("room")).collect();
        assert!(gate.admit(address(1), 0, 3).is_none(), "the fourth from one address");
        // another address is not affected
        assert!(gate.admit(address(2), 0, 3).is_some());
        drop(held);
        assert!(gate.admit(address(1), 0, 3).is_some(), "places come back");
    }

    #[test]
    fn the_whole_process_is_capped_too() {
        let gate = PreAuthGate::default();
        let a = gate.admit(address(10), 2, 0).expect("first");
        let _b = gate.admit(address(11), 2, 0).expect("second");
        assert!(gate.admit(address(12), 2, 0).is_none());
        drop(a);
        assert!(gate.admit(address(12), 2, 0).is_some());
    }

    #[test]
    fn zero_means_no_limit() {
        let gate = PreAuthGate::default();
        let held: Vec<_> = (0..50).map(|_| gate.admit(address(20), 0, 0).unwrap()).collect();
        assert_eq!(held.len(), 50);
    }

    #[test]
    fn an_ipv4_address_written_as_ipv6_counts_as_one() {
        let gate = PreAuthGate::default();
        let v6: IpAddr = "::ffff:198.51.100.30".parse().unwrap();
        let _a = gate.admit(address(30), 0, 1).expect("first");
        assert!(gate.admit(v6, 0, 1).is_none());
    }

    #[test]
    fn a_login_holds_a_number_of_sockets() {
        let slots = LoginSlots::default();
        let held: Vec<_> = (0..4).map(|_| slots.take("login", 4).expect("room")).collect();
        assert!(slots.take("login", 4).is_none());
        assert!(slots.take("other login", 4).is_some());
        drop(held);
        assert!(slots.take("login", 4).is_some());
    }
}

//! SGM6 owner-local publication policy, independent of graphics APIs.
//! The caller must prove access closure, not infer it from observed reads.
//! All mutations are serialized by the owning resource. Preparation may run
//! outside that lock, but publication must use the original ticket.

use std::sync::Arc;

#[derive(Clone, Copy, Default)]
pub(crate) struct AccessContract {
    /// Every possible consumer uses the codec-aware reader.
    pub(crate) specialized_only: bool,
    /// Guest addresses, ordinary descriptors, or exported raw buffer handles.
    pub(crate) externally_addressable: bool,
    pub(crate) writable: bool,
    pub(crate) aliased: bool,
    pub(crate) fixed_function: bool,
}

impl AccessContract {
    fn eligible(self) -> bool {
        self.specialized_only
            && !self.externally_addressable
            && !self.writable
            && !self.aliased
            && !self.fixed_function
    }
}

#[derive(Clone)]
pub(crate) struct Ticket {
    owner: Arc<()>,
    epoch: u64,
}

/// Owns the current representation only. Older generations are kept by
/// recording/submission leases; their memory reservation follows the Arc.
/// No global address-keyed directory, raw GPU VA, or replacement of a Shadow.
pub(crate) struct Owner<T> {
    identity: Arc<()>,
    epoch: u64,
    allowed: bool,
    current: Option<Arc<T>>,
}

impl<T> Owner<T> {
    pub(crate) fn new(contract: AccessContract) -> Self {
        Self {
            identity: Arc::new(()),
            epoch: 0,
            allowed: contract.eligible(),
            current: None,
        }
    }

    /// Preparing a representation cannot supersede a published generation.
    pub(crate) fn begin(&self) -> Option<Ticket> {
        (self.allowed && self.current.is_none()).then(|| Ticket {
            owner: Arc::clone(&self.identity),
            epoch: self.epoch,
        })
    }

    fn accepts(&self, ticket: &Ticket) -> bool {
        self.allowed && self.epoch == ticket.epoch && Arc::ptr_eq(&self.identity, &ticket.owner)
    }

    /// Publish once. A failed or outdated preparation returns its ownership
    /// unchanged; the caller can drop it without touching the current entry.
    pub(crate) fn publish(&mut self, ticket: &Ticket, value: Arc<T>) -> Result<(), Arc<T>> {
        if !self.accepts(ticket) || self.current.is_some() {
            return Err(value);
        }
        self.current = Some(value);
        Ok(())
    }

    /// A previously prepared ticket cannot acquire a newer generation.
    pub(crate) fn lease(&self, ticket: &Ticket) -> Option<Arc<T>> {
        if !self.accepts(ticket) {
            return None;
        }
        self.current.clone()
    }

    /// Called before a new immutable snapshot is prepared. In-flight readers
    /// retain the old immutable bytes. Exhaustion permanently disables
    /// compression rather than reusing a generation number.
    pub(crate) fn invalidate(&mut self) {
        self.current = None;
        if let Some(next) = self.epoch.checked_add(1) {
            self.epoch = next;
        } else {
            self.allowed = false;
        }
    }

    /// An incompatible or unknown access permanently disables compressed
    /// publication for this owner. The caller must establish the correct
    /// raw representation before exposing it; this does not materialize it.
    pub(crate) fn require_raw(&mut self) {
        self.allowed = false;
        self.current = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn closed() -> AccessContract {
        AccessContract { specialized_only: true, ..Default::default() }
    }

    #[test]
    fn only_explicit_closed_readers_are_eligible() {
        for mask in 0..32 {
            let contract = AccessContract {
                specialized_only: mask & 1 != 0,
                externally_addressable: mask & 2 != 0,
                writable: mask & 4 != 0,
                aliased: mask & 8 != 0,
                fixed_function: mask & 16 != 0,
            };
            assert_eq!(Owner::<u32>::new(contract).begin().is_some(), mask == 1);
        }
    }

    #[test]
    fn stale_prepare_cannot_publish_after_invalidation() {
        let mut owner = Owner::new(closed());
        let stale = owner.begin().unwrap();
        owner.invalidate();
        let fresh = owner.begin().unwrap();
        let old = Arc::new(1);
        let rejected = owner.publish(&stale, Arc::clone(&old)).unwrap_err();
        assert!(Arc::ptr_eq(&old, &rejected));
        owner.publish(&fresh, Arc::new(2)).unwrap();
        assert!(owner.lease(&stale).is_none());
        assert_eq!(*owner.lease(&fresh).unwrap(), 2);
    }

    #[test]
    fn owner_identity_prevents_reused_address_aba() {
        let old = Owner::<u32>::new(closed());
        let stale = old.begin().unwrap();
        drop(old);
        let mut new = Owner::new(closed());
        let current = new.begin().unwrap();
        assert!(new.publish(&stale, Arc::new(1)).is_err());
        new.publish(&current, Arc::new(2)).unwrap();
        assert!(new.lease(&stale).is_none());
    }

    #[test]
    fn concurrent_preparations_have_one_publication() {
        let mut owner = Owner::new(closed());
        let a = owner.begin().unwrap();
        let b = owner.begin().unwrap();
        owner.publish(&b, Arc::new(2)).unwrap();
        assert!(owner.publish(&a, Arc::new(1)).is_err());
        assert!(owner.begin().is_none());
        assert_eq!(*owner.lease(&a).unwrap(), 2);
    }

    #[test]
    fn old_lease_survives_new_snapshot_and_owner_drop() {
        let mut owner = Owner::new(closed());
        let a = owner.begin().unwrap();
        owner.publish(&a, Arc::new(11)).unwrap();
        let lease = owner.lease(&a).unwrap();
        let weak = Arc::downgrade(&lease);
        owner.invalidate();
        let b = owner.begin().unwrap();
        owner.publish(&b, Arc::new(22)).unwrap();
        assert_eq!(*lease, 11);
        assert!(owner.lease(&a).is_none());
        assert_eq!(*owner.lease(&b).unwrap(), 22);
        drop(owner);
        assert!(weak.upgrade().is_some());
        drop(lease);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn raw_transition_rejects_pending_and_future_preparations() {
        let mut owner = Owner::new(closed());
        let ticket = owner.begin().unwrap();
        owner.require_raw();
        assert!(owner.publish(&ticket, Arc::new(3)).is_err());
        owner.invalidate();
        assert!(owner.begin().is_none());
        assert!(owner.lease(&ticket).is_none());
    }

    #[test]
    fn raw_transition_does_not_destroy_recorded_lease() {
        let mut owner = Owner::new(closed());
        let ticket = owner.begin().unwrap();
        owner.publish(&ticket, Arc::new(7)).unwrap();
        let lease = owner.lease(&ticket).unwrap();
        owner.require_raw();
        assert_eq!(*lease, 7);
        assert!(owner.lease(&ticket).is_none());
        assert!(owner.begin().is_none());
    }

    #[test]
    fn epoch_exhaustion_never_reuses_old_ticket() {
        let mut owner = Owner::new(closed());
        owner.epoch = u64::MAX;
        let last = owner.begin().unwrap();
        owner.invalidate();
        assert!(owner.publish(&last, Arc::new(1)).is_err());
        assert!(owner.begin().is_none());
    }
}

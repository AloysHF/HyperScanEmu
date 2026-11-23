//! Unified peripheral event scheduler (MAME-style, as Flick's sched.c).
//!
//! Devices register their next discrete event through
//! [`EventScheduler::schedule`]; the bus advance path chunks emulated time
//! at those boundaries so every device event fires inside the segment that
//! ends on it, and the idle-loop fast-forward consumes the same registry.

/// A discrete peripheral event the scheduler tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchedEvent {
    /// A timer's counter reaches its wrap point.
    Timer { index: usize },
    /// The pending I2C transfer completes.
    I2cTransfer,
    /// The CD drive finishes its seek stall.
    CdSeek,
    /// The PPU reaches the vblank start line.
    VblankStart,
    /// The PPU reaches the end of the frame.
    FrameEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    due: u64,
    event: SchedEvent,
    /// Registration order, so equal-due entries pop deterministically.
    seq: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct EventScheduler {
    entries: Vec<Entry>,
    next_seq: u64,
    now: u64,
}

impl EventScheduler {
    /// Register an event at an absolute cycle. Re-registering an event kind
    /// replaces its previous entry (one pending event per kind).
    pub(crate) fn schedule(&mut self, due: u64, event: SchedEvent) {
        self.cancel(event);
        let seq = self.next_seq;
        self.next_seq += 1;
        let entry = Entry { due, event, seq };
        let position = self
            .entries
            .partition_point(|existing| (existing.due, existing.seq) <= (due, seq));
        self.entries.insert(position, entry);
    }

    /// Drop the pending entry for an event kind, if any.
    pub(crate) fn cancel(&mut self, event: SchedEvent) {
        self.entries.retain(|entry| entry.event != event);
    }

    /// The earliest registered due cycle, if anything is pending.
    pub(crate) fn next_due(&self) -> Option<u64> {
        self.entries.first().map(|entry| entry.due)
    }

    /// Pop every entry due at or before the current time. The caller fires
    /// the popped events through the owning device's handler.
    pub(crate) fn pop_due(&mut self) -> Vec<SchedEvent> {
        let now = self.now;
        let position = self.entries.partition_point(|entry| entry.due <= now);
        self.entries
            .drain(..position)
            .map(|entry| entry.event)
            .collect()
    }

    /// Move the scheduler clock forward.
    pub(crate) fn advance(&mut self, cycles: u64) {
        self.now += cycles;
    }

    /// Current scheduler cycle.
    pub(crate) fn now(&self) -> u64 {
        self.now
    }

    /// Drop all registrations, keeping the clock (the next rebuild
    /// re-registers everything from live device state).
    pub(crate) fn clear_entries(&mut self) {
        self.entries.clear();
    }

    /// Drop all registrations and the clock (state reload).
    pub(crate) fn reset(&mut self) {
        self.clear_entries();
        self.next_seq = 0;
        self.now = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_pop_in_due_order_with_registration_ties() {
        let mut scheduler = EventScheduler::default();
        scheduler.schedule(100, SchedEvent::CdSeek);
        scheduler.schedule(50, SchedEvent::I2cTransfer);
        scheduler.schedule(50, SchedEvent::FrameEnd);

        scheduler.advance(50);
        let fired = scheduler.pop_due();
        assert_eq!(fired.len(), 2);
        assert_eq!(scheduler.next_due(), Some(100));

        scheduler.advance(50);
        let fired = scheduler.pop_due();
        assert_eq!(fired, vec![SchedEvent::CdSeek]);
        assert!(scheduler.pop_due().is_empty());
    }

    #[test]
    fn re_registering_replaces_the_pending_entry() {
        let mut scheduler = EventScheduler::default();
        scheduler.schedule(100, SchedEvent::Timer { index: 0 });
        scheduler.schedule(80, SchedEvent::Timer { index: 0 });

        scheduler.advance(80);
        let fired = scheduler.pop_due();
        assert_eq!(fired, vec![SchedEvent::Timer { index: 0 }]);
        assert!(scheduler.next_due().is_none());
    }

    #[test]
    fn reset_clears_registrations_and_the_clock() {
        let mut scheduler = EventScheduler::default();
        scheduler.schedule(100, SchedEvent::VblankStart);
        scheduler.advance(40);
        scheduler.reset();

        assert_eq!(scheduler.now(), 0);
        assert!(scheduler.pop_due().is_empty());

        // clear_entries keeps the clock: rebuilds re-register relative to it.
        scheduler.schedule(100, SchedEvent::VblankStart);
        scheduler.advance(40);
        scheduler.clear_entries();
        assert_eq!(scheduler.now(), 40);
        assert!(scheduler.pop_due().is_empty());
    }
}

//! Exclusive access is a line state, not a transfer protocol. The one-shot
//! alarm advances a reservation even when the opener never calls poll.

use super::{
    Port,
    transport::{Phase, deadline, drain_check},
};
use crate::{
    errno::{self, Errno},
    time,
};
use core::sync::atomic::Ordering;

pub(super) const RECOVERY_SECONDS: u64 = 12;

#[derive(Clone, Copy)]
pub(super) struct Reservation {
    pub id: u64,
    pub emergency: usize,
}

impl Port {
    pub(super) fn reserve(&self) -> Result<Reservation, Errno> {
        let emergency = self.generation.load(Ordering::SeqCst);
        let mut line = self.line.lock();
        if line.phase != Phase::Text || time::now_counter() < line.recover_until {
            return Err(errno::EBUSY);
        }
        if !self.unchanged(emergency) {
            return Err(errno::EIO);
        }
        let id = line
            .epoch
            .checked_add(1)
            .expect("console: RX epoch exhausted");
        line.transition(Phase::Opening { id, emergency });
        drop(line);
        self.notify();
        self.advance();
        Ok(Reservation { id, emergency })
    }

    pub(super) fn alarm_at(&self, deadline: u64) {
        #[cfg(not(test))]
        self.alarm.request(deadline);
        #[cfg(test)]
        super::tests::arm(self.alarm, deadline);
    }

    // Only the current state matters: an earlier session's alarm can neither
    // grant a stale owner access nor shorten recovery. Do not nest the time
    // lock or scheduler inside the transport lock.
    pub(super) fn advance(&self) {
        let mut line = self.line.lock();
        let now = time::now_counter();
        match line.phase {
            Phase::Opening { id, emergency } => {
                if !self.unchanged(emergency) || line.tx.failed {
                    drop(line);
                    self.notify();
                    return;
                }
                if line.tx.armed() {
                    return; // Normal refill IRQ owns the remaining queue.
                }
                let idle = if line.tx.idle() {
                    (line.hardware.tx_idle)()
                } else {
                    0
                };
                match idle {
                    1 => {
                        line.drain_rx(true);
                        line.rx.clear();
                        line.raw_activity = false;
                        line.recover_until = 0;
                        line.transition(Phase::Active { id, emergency });
                    }
                    0 => {
                        // No IRQ for the last stop bit or a concurrent prime.
                        drop(line);
                        self.alarm_at(drain_check());
                        return;
                    }
                    _ => line.tx.failed = true,
                }
            }
            Phase::Text if line.recover_until != 0 => {
                if now < line.recover_until {
                    let until = line.recover_until;
                    drop(line);
                    self.alarm_at(until);
                    return;
                }
                line.recover_until = 0;
            }
            _ => return,
        }
        drop(line);
        self.notify();
    }

    pub(super) fn release(&self, owner: Reservation, abandoned: bool) {
        let mut line = self.line.lock();
        let mut recovery = None;
        match line.phase {
            Phase::Opening { id, .. } if id == owner.id => {
                // Earlier text may still be queued. Do not discard it.
                line.tx.failed = false;
            }
            Phase::Active { id, .. } if id == owner.id => {
                let revoked = !self.unchanged(owner.emergency);
                if (abandoned && line.raw_activity)
                    || line.rx.damaged()
                    || line.tx.failed
                    || revoked
                {
                    let until = deadline(time::now_counter(), RECOVERY_SECONDS);
                    line.recover_until = until;
                    recovery = Some(until);
                }
                // A clean close hands queued raw bytes to the transport. Even
                // after RX loss the peer must still receive a queued CAN.
                if abandoned || line.tx.failed || revoked {
                    line.tx.abort_raw();
                }
                line.rx.clear();
                line.drain_rx(true);
            }
            _ => return,
        }
        line.transition(Phase::Text);
        drop(line);
        if let Some(until) = recovery {
            self.alarm_at(until);
        }
        self.notify();
    }
}

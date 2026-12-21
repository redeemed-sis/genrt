//! Manual Pi fixture, compiled only in disposable source exports. CPU3 owns
//! the histograms. Sample and report with local IRQs masked; no allocation.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

struct Histogram {
    bins: [AtomicU64; 1024],
    sum: AtomicU64,
    max: AtomicU64,
}

impl Histogram {
    const fn new() -> Self {
        Self {
            bins: [const { AtomicU64::new(0) }; 1024],
            sum: AtomicU64::new(0),
            max: AtomicU64::new(0),
        }
    }

    fn add(&self, ticks: u64) {
        let bin = &self.bins[ticks.min(1023) as usize];
        bin.store(bin.load(Relaxed) + 1, Relaxed);
        self.sum.store(self.sum.load(Relaxed) + ticks, Relaxed);
        self.max.store(self.max.load(Relaxed).max(ticks), Relaxed);
    }

    fn drain(&self, name: &str) {
        let n: u64 = self.bins.iter().map(|b| b.load(Relaxed)).sum();
        if n == 0 {
            return;
        }
        let mut rank = [0; 3];
        let mut seen = 0;
        for (i, bin) in self.bins.iter().enumerate() {
            let end = seen + bin.load(Relaxed);
            for (p, value) in [50, 95, 99].into_iter().zip(&mut rank) {
                if seen * 100 < p * n && end * 100 >= p * n {
                    *value = i;
                }
            }
            seen = end;
            bin.store(0, Relaxed);
        }
        crate::kprintln!(
            "TICKS {} n={} sum={} p50={} p95={} p99={} max={}",
            name,
            n,
            self.sum.swap(0, Relaxed),
            rank[0],
            rank[1],
            rank[2],
            self.max.swap(0, Relaxed)
        );
    }
}

static IRQ: Histogram = Histogram::new();
static BLOCK: Histogram = Histogram::new();
static RESUME: Histogram = Histogram::new();
static RR: Histogram = Histogram::new();
static PENDING: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    fn arch_profile_counter() -> u64;
}

pub(crate) fn now() -> u64 {
    // SAFETY: the diagnostic link provides the ordered EL1 counter hook.
    unsafe { arch_profile_counter() }
}

fn local() -> bool {
    crate::cpu::current_id().is_ok_and(|id| id.index() == 3)
}

pub(crate) fn trigger() {
    if local() {
        PENDING.store(PENDING.load(Relaxed) + 1, Relaxed);
        crate::cpu::notify_scheduler(crate::cpu::current_id().unwrap());
    }
}

#[unsafe(no_mangle)]
extern "C" fn pi_irq_sample(start: u64, end: u64) {
    if local() && PENDING.load(Relaxed) != 0 {
        IRQ.add(end - start);
        PENDING.store(PENDING.load(Relaxed) - 1, Relaxed);
    }
}

pub(crate) fn block(start: u64) {
    let elapsed = now() - start;
    if local() {
        BLOCK.add(elapsed);
    }
}

pub(crate) fn resume(start: u64, from_idle: bool) {
    let elapsed = now() - start;
    if local() {
        if from_idle {
            // Ignore the initial dispatch of the command itself.
            if BLOCK.sum.load(Relaxed) != 0 {
                RESUME.add(elapsed);
            }
        } else {
            RR.add(elapsed);
        }
    }
}

pub(crate) fn finish() {
    if local() {
        IRQ.drain("ipi");
        BLOCK.drain("block");
        RESUME.drain("resume");
        RR.drain("rr");
        if PENDING.swap(0, Relaxed) != 0 {
            crate::kprintln!("INVALID missing IPI");
        }
    }
}

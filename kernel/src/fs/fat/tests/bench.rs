//! Opt-in Linux host comparison. This measures the FAT path, not SD media.
use super::*;
use rustix::time::{ClockId, clock_gettime};
use std::time::Instant;

fn cpu_ns() -> u64 {
    let t = clock_gettime(ClockId::ThreadCPUTime);
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

#[test]
#[ignore = "diagnostic timings; run in release with --nocapture"]
fn sequential_io() {
    const TOTAL: usize = 256 * 1024;
    let (fs, faults, first_data) = traced_fixture();
    let node = create(&fs, b"BENCH.BIN");
    std::println!(
        "op bytes calls payload_requests payload_sectors metadata_requests metadata_sectors wall_ns/op cpu_ns/op MiB/s"
    );
    for length in [512, 4096, 16384, 65536, TOTAL] {
        let calls = TOTAL / length;
        let mut req = Request::new(Operation::Stat);
        req.buffer = vec![0; length];
        let mut times = [[(0u64, 0u64); 9]; 3];
        let mut counts = [[0usize; 4]; 3];
        for trial in 0..=times[0].len() {
            perform(&fs, node, Operation::Truncate { size: 0 }).unwrap();
            for (phase, samples) in times.iter_mut().enumerate() {
                req.buffer.fill([1, 2, 0][phase]);
                // Count one separate untimed pass; never grow the trace in a timed pass.
                if trial == 0 {
                    faults.lock().unwrap().trace = Some(Vec::new());
                }
                let cpu = cpu_ns();
                let start = Instant::now();
                for offset in (0..TOTAL).step_by(length) {
                    let offset = offset as u64;
                    req.operation = if phase == 2 {
                        Operation::Read {
                            offset,
                            limit: length,
                        }
                    } else {
                        Operation::Write {
                            offset,
                            append: false,
                        }
                    };
                    assert!(
                        matches!(execute(&fs, node, &mut req), Ok(Reply::Io {count, next})
                        if count == length && next == offset + length as u64)
                    );
                }
                let elapsed = start.elapsed().as_nanos() as u64;
                let cpu = cpu_ns() - cpu;
                if trial == 0 {
                    for (sector, n) in faults.lock().unwrap().trace.take().unwrap() {
                        let i = if sector >= first_data { 0 } else { 2 };
                        counts[phase][i] += 1;
                        counts[phase][i + 1] += n;
                    }
                    assert_eq!(counts[phase][1] * SECTOR_SIZE, TOTAL);
                } else {
                    samples[trial - 1] = (elapsed, cpu);
                }
                if phase == 2 {
                    assert!(req.buffer.iter().all(|&b| b == 2));
                }
            }
        }
        for (i, op) in ["grow", "overwrite", "read"].iter().enumerate() {
            times[i].sort_unstable();
            let (wall, cpu) = times[i][times[i].len() / 2];
            let [data, sectors, meta, meta_sectors] = counts[i];
            std::println!(
                "{op} {length} {calls} {data} {sectors} {meta} {meta_sectors} {} {} {:.2}",
                wall / calls as u64,
                cpu / calls as u64,
                250_000_000.0 / wall as f64
            );
        }
    }
}

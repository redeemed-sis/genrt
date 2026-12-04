use super::*;
use std::{cell::Cell, vec, vec::Vec};

std::thread_local! { static TICKS: Cell<u64> = const { Cell::new(0) }; }
fn now() -> u64 {
    TICKS.with(|ticks| {
        let value = ticks.get();
        ticks.set(value.wrapping_add(1));
        value
    })
}

#[derive(Clone, Copy)]
enum Fault {
    None,
    StuckCommand,
    StallData,
    CrcTail,
    LateReadCrc,
    LateSwitchCrc,
    R1,
    Timeout,
    MissingBusy,
}

struct Model {
    regs: [u32; 21],
    commands: Vec<(u32, u32, u32)>,
    writes: Vec<(usize, u32)>,
    fault: Fault,
    wide: bool,
    sdsc: bool,
    // Group 1 selection in the card's check/set replies; None lacks class 10.
    switch: Option<(u8, u8)>,
    active: u32,
    words: usize,
    total: usize,
    programming: usize,
}

impl Model {
    fn new(wide: bool) -> Self {
        let mut regs = [0; 21];
        // U-Boot state is deliberately unsuitable for adoption.
        regs[CMD / 4] = NEW | WRITE | 25;
        regs[HCFG / 4] = WIDE_EXT;
        regs[HSTS / 4] = ERRORS;
        Self {
            regs,
            commands: Vec::new(),
            writes: Vec::new(),
            fault: Fault::None,
            wide,
            sdsc: false,
            switch: None,
            active: 0,
            words: 0,
            total: 0,
            programming: 0,
        }
    }

    fn command(&mut self, value: u32) {
        let cmd = value & 0x3f;
        let arg = self.regs[ARG / 4];
        self.commands.push((cmd, arg, value & !0x3f));
        self.regs[CMD / 4] = value & !NEW;
        self.regs[RSP0 / 4] = 0x900; // READY_FOR_DATA, TRAN
        match cmd {
            0 => assert_eq!(self.regs[HCFG / 4] & WIDE_EXT, 0),
            8 => self.regs[RSP0 / 4] = 0x1aa,
            41 => {
                self.regs[RSP0 / 4] = 0x80ff_8000 | if self.sdsc { 0 } else { 1 << 30 };
                self.regs[HSTS / 4] |= CRC7; // R3 has no CRC
                self.regs[CMD / 4] |= FAIL;
            }
            3 => self.regs[RSP0 / 4] = 0x1234_0700,
            9 => {
                // High-first CSD v2, READ_BL_LEN=9, C_SIZE=0x12345.
                for (i, word) in [0x4000_0032, 0x0009_0001, 0x2345_0000, 0]
                    .iter()
                    .enumerate()
                {
                    self.regs[(RSP0 + (3 - i) * 4) / 4] = *word;
                }
                if self.switch.is_some() {
                    self.regs[(RSP0 + 8) / 4] |= 1 << 30;
                }
            }
            55 => self.regs[RSP0 / 4] |= 1 << 5,
            6 if value & READ != 0 => {
                assert!(self.switch.is_some());
                assert_ne!(self.commands[self.commands.len() - 2].0, 55);
                assert!(matches!(arg, 0x00ff_fff1 | 0x80ff_fff1));
                assert_eq!(self.regs[HBCT / 4], 64);
                assert_eq!(self.regs[HBLC / 4], 1);
                assert_eq!(self.regs[CDIV / 4], 14); // Both commands at 25 MHz.
                self.active = cmd;
                self.words = 0;
                self.total = 16;
            }
            6 if !self.wide => self.regs[RSP0 / 4] |= 1 << 22,
            13 if self.programming > 0 => {
                self.programming -= 1;
                self.regs[RSP0 / 4] = 7 << 9;
            }
            17 | 18 | 24 | 25 => {
                self.active = cmd;
                self.words = 0;
                self.total = self.regs[HBLC / 4] as usize * 128;
                assert_eq!(self.regs[HBCT / 4], 512);
                assert_eq!(value & (READ | WRITE), if cmd <= 18 { READ } else { WRITE });
                match self.fault {
                    Fault::StuckCommand => self.regs[CMD / 4] |= NEW,
                    Fault::R1 => self.regs[RSP0 / 4] |= 1 << 26,
                    Fault::Timeout => self.regs[HSTS / 4] |= RW_TIMEOUT,
                    _ => {}
                }
            }
            12 => {
                self.active = 0;
            }
            _ => {}
        }
        if value & BUSYWAIT != 0 && !(cmd == 12 && matches!(self.fault, Fault::MissingBusy)) {
            assert_ne!(self.regs[HCFG / 4] & BUSY_ENABLE, 0);
            self.regs[HSTS / 4] |= BUSY;
        }
    }

    fn word(&mut self) -> u32 {
        assert!(self.words < self.total);
        self.words += 1;
        if self.active >= 24 && self.words.is_multiple_of(128) {
            assert_ne!(self.regs[HCFG / 4] & BLOCK_ENABLE, 0);
            self.regs[HSTS / 4] |= BLOCK;
        }
        if self.words == self.total && matches!(self.fault, Fault::CrcTail) {
            self.regs[HSTS / 4] |= CRC16;
        }
        self.words as u32
    }
}

impl Registers for Model {
    fn read(&mut self, offset: usize) -> u32 {
        if offset == EDM {
            if self.active == 6
                && self.words == self.total
                && matches!(self.fault, Fault::LateSwitchCrc)
            {
                self.regs[HSTS / 4] |= CRC16;
                return FSM_DATA;
            }
            let (fill, state) = match self.active {
                6 | 17 | 18 if self.words < self.total => (
                    if matches!(self.fault, Fault::StallData) {
                        0
                    } else {
                        16
                    },
                    2,
                ),
                6 | 17 | 18 => (0, 4),
                24 | 25 if self.words == self.total => (0, 0xa),
                24 | 25 => (0, 3),
                _ => (0, 1),
            };
            return (self.regs[EDM / 4] & THRESHOLDS) | (fill << 4) | state;
        }
        if offset == DATA {
            if self.active == 6 {
                let (check, set) = self.switch.unwrap();
                let mut status = [0u8; 64];
                status[13] = 3; // Default Speed and High Speed.
                status[16] = if self.regs[ARG / 4] >> 31 == 0 {
                    check
                } else {
                    set
                };
                status[17] = 1;
                let start = self.words * 4;
                self.word();
                return u32::from_le_bytes(status[start..start + 4].try_into().unwrap());
            }
            return self.word();
        }
        self.regs[offset / 4]
    }

    fn write(&mut self, offset: usize, value: u32) {
        self.writes.push((offset, value));
        match offset {
            HSTS => {
                if matches!(self.fault, Fault::LateReadCrc)
                    && self.active == 18
                    && self.words == self.total
                {
                    // Last CRC arrives after the command's status check but
                    // before W1C, modeling an interrupt in that window.
                    self.regs[HSTS / 4] |= CRC16;
                    self.fault = Fault::None;
                }
                self.regs[HSTS / 4] &= !value;
            }
            CMD if value & NEW != 0 => self.command(value),
            DATA => {
                assert_eq!(value, 0x5a5a_5a5a);
                self.word();
            }
            EDM if value & FORCE_DATA != 0 => {
                self.active = 0;
            }
            _ => self.regs[offset / 4] = value,
        }
    }
}

fn device(wide: bool) -> Sdhost<Model> {
    TICKS.with(|ticks| ticks.set(0));
    Sdhost::new(Model::new(wide), 400_000_000, true, now, 10_000)
        .unwrap()
        .0
}

#[test]
fn init_clock_geometry_and_width() {
    for wide in [false, true] {
        let dev = device(wide);
        assert_eq!(dev.capacity_sectors(), 0x12346 * 1024);
        assert_eq!(dev.hcfg & WIDE_EXT != 0, wide);
        assert_eq!(
            dev.io.commands.iter().map(|c| c.0).collect::<Vec<_>>(),
            [0, 8, 55, 41, 2, 3, 9, 7, 13, 55, 6, 13]
        );
        assert_eq!(dev.io.commands[3].1, 0x40ff_8000);
        assert_eq!(dev.io.commands[6].1, 0x1234_0000);
        assert!(dev.io.writes.contains(&(CDIV, 998)));
        assert!(dev.io.writes.contains(&(TOUT, 200_000)));
        assert_eq!(dev.io.regs[CDIV / 4], 14);
        assert_eq!(dev.io.regs[TOUT / 4], 12_500_000);
        assert_eq!(dev.io.regs[EDM / 4] & THRESHOLDS, FOUR_WORDS);
        assert!(
            dev.io
                .writes
                .iter()
                .filter(|w| w.0 == HCFG)
                .all(|w| w.1 & SLOW_CARD != 0)
        );
    }
    let mut legacy = Model::new(false);
    legacy.sdsc = true;
    assert!(matches!(
        Sdhost::new(legacy, 400_000_000, true, now, 10_000),
        Err(BlockError::Unsupported)
    ));
    assert_eq!(divider(400_000_001, 400_000), Ok((999, 399_601)));
    assert_eq!(divider(0, 400_000), Err(BlockError::Unsupported));
    assert_eq!(divider(u32::MAX, 400_000), Err(BlockError::Unsupported));
    assert_eq!(
        card_geometry([0x4000_0000, 0x0009_003f, 0xffff_0000, 1 << 12]),
        Ok((1 << 32, true))
    );
    assert_eq!(card_geometry([0; 4]), Err(BlockError::Unsupported));
}

#[test]
fn high_speed_requires_board_permission_and_card_confirmation() {
    for (allow, check, set, switches, hz) in [
        (false, 1, 1, 0, 25_000_000),
        (true, 0xf, 1, 1, 25_000_000),
        (true, 1, 0, 2, 25_000_000),
        (true, 1, 1, 2, 50_000_000),
    ] {
        let mut card = Model::new(true);
        card.switch = Some((check, set));
        let (mut dev, upper_hz) = Sdhost::new(card, 400_000_000, allow, now, 10_000).unwrap();
        assert_eq!(upper_hz, hz);
        assert_eq!(dev.io.regs[CDIV / 4], 400_000_000 / hz - 2);
        assert_eq!(
            dev.io
                .commands
                .iter()
                .filter(|c| c.0 == 6 && c.2 & READ != 0)
                .count(),
            switches
        );
        dev.read_sectors(0, &mut [0; 512]).unwrap();
    }
    let mut card = Model::new(true);
    card.switch = Some((0xf, 0));
    card.fault = Fault::LateSwitchCrc;
    assert!(matches!(
        Sdhost::new(card, 400_000_000, true, now, 10_000),
        Err(BlockError::Io)
    ));
}

#[test]
fn read_write_native_multiblock_and_sync() {
    let mut dev = device(true);
    for blocks in [1, 2, 128] {
        let before = dev.io.commands.len();
        // Deliberately not word-aligned, though still sector-sized.
        let mut bytes = vec![0; blocks * 512 + 1];
        dev.read_sectors(7, &mut bytes[1..]).unwrap();
        assert_eq!(&bytes[1..5], &1u32.to_le_bytes());
        assert_eq!(
            &bytes[bytes.len() - 4..],
            &(blocks as u32 * 128).to_le_bytes()
        );
        dev.write_sectors(9, &vec![0x5a; blocks * 512]).unwrap();
        let commands = &dev.io.commands[before..];
        assert_eq!(
            commands
                .iter()
                .filter(|c| c.0 == if blocks == 1 { 17 } else { 18 })
                .count(),
            1
        );
        assert_eq!(
            commands
                .iter()
                .filter(|c| c.0 == if blocks == 1 { 24 } else { 25 })
                .count(),
            1
        );
        assert_eq!(
            commands.iter().filter(|c| c.0 == 12).count(),
            if blocks == 1 { 0 } else { 2 }
        );
        assert!(
            commands
                .iter()
                .filter(|c| c.0 == 17 || c.0 == 18)
                .all(|c| c.1 == 7)
        );
        assert!(
            commands
                .iter()
                .filter(|c| c.0 == 24 || c.0 == 25)
                .all(|c| c.1 == 9)
        );
    }
    let before = dev.io.commands.len();
    dev.io.programming = 2;
    dev.sync().unwrap();
    assert_eq!(
        dev.io.commands[before..]
            .iter()
            .map(|c| c.0)
            .collect::<Vec<_>>(),
        [13, 13, 13]
    );
}

#[test]
fn bounds_and_readonly_do_not_submit() {
    let mut dev = device(false);
    let before = dev.io.commands.len();
    assert_eq!(
        dev.read_sectors(0, &mut [0; 1]),
        Err(BlockError::InvalidBuffer)
    );
    assert_eq!(
        dev.write_sectors(0, &vec![0; 129 * 512]),
        Err(BlockError::TransferTooLarge)
    );
    assert_eq!(
        dev.write_sectors(u64::MAX, &[0; 512]),
        Err(BlockError::OutOfBounds)
    );
    assert_eq!(
        dev.read_sectors(dev.capacity - 1, &mut [0; 1024]),
        Err(BlockError::OutOfBounds)
    );
    dev.read_sectors(dev.capacity, &mut []).unwrap();
    dev.write_sectors(dev.capacity, &[]).unwrap();
    dev.readonly = true;
    assert!(dev.is_read_only());
    assert_eq!(dev.write_sectors(0, &[0; 512]), Err(BlockError::ReadOnly));
    assert_eq!(dev.io.commands.len(), before);
    assert!(!dev.poisoned);
}

#[test]
fn failures_are_bounded_poison_without_replay_or_powercycle() {
    for (fault, write, error) in [
        (Fault::StuckCommand, false, BlockError::Timeout),
        (Fault::StallData, false, BlockError::Timeout),
        (Fault::CrcTail, true, BlockError::Io),
        (Fault::CrcTail, false, BlockError::Io),
        (Fault::LateReadCrc, false, BlockError::Io),
        (Fault::R1, true, BlockError::Io),
        (Fault::Timeout, false, BlockError::Timeout),
        (Fault::MissingBusy, true, BlockError::Timeout),
    ] {
        let mut dev = device(true);
        dev.io.fault = fault;
        let before = dev.io.writes.len();
        TICKS.with(|ticks| ticks.set(u64::MAX - 100));
        let result = if write {
            dev.write_sectors(0, &[0x5a; 1024])
        } else {
            dev.read_sectors(0, &mut [0; 1024])
        };
        assert_eq!(result, Err(error));
        assert!(dev.poisoned);
        assert_eq!(
            dev.io
                .commands
                .iter()
                .filter(|c| matches!(c.0, 17 | 18 | 24 | 25))
                .count(),
            1
        );
        assert!(dev.io.writes[before..].iter().all(|w| w.0 != VDD));
        let commands = dev.io.commands.len();
        assert_eq!(
            dev.read_sectors(0, &mut [0; 512]),
            Err(BlockError::Poisoned)
        );
        assert_eq!(dev.write_sectors(0, &[0; 512]), Err(BlockError::Poisoned));
        assert_eq!(dev.sync(), Err(BlockError::Poisoned));
        assert_eq!(dev.io.commands.len(), commands);
    }
}

//! SD initialization, command deadlines and bounded FIFO transfers.

use super::{IDENTIFICATION_HZ, MIN_IDENTIFICATION_HZ, registers::*};
use core::time::Duration;
use kernel::block::{BlockDevice, BlockError, SECTOR_SIZE, validate_transfer};
use kernel::time::{Deadline, PollClock};

const OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
const POWER_SETTLE: Duration = Duration::from_millis(20);
const RESET_SETTLE: Duration = Duration::from_millis(1);
const CARD_POLL_INTERVAL: Duration = Duration::from_millis(1);
const DEFAULT_SPEED_HZ: u32 = 25_000_000;
const HIGH_SPEED_HZ: u32 = 50_000_000;

// SD Physical Layer command indices. ACMD indices require a preceding CMD55.
#[repr(u32)]
#[derive(Clone, Copy)]
enum CardCommand {
    GoIdle = 0,
    AllSendCid = 2,
    SendRelativeAddr = 3,
    SwitchFunction = 6, // Native CMD6; after CMD55 the same index is SET_BUS_WIDTH.
    SelectCard = 7,
    SendIfCond = 8,
    SendCsd = 9,
    StopTransmission = 12,
    SendStatus = 13,
    ReadSingle = 17,
    ReadMultiple = 18,
    WriteSingle = 24,
    WriteMultiple = 25,
    AppSendOpCond = 41,
    AppCmd = 55,
}

const IF_COND: u32 = (1 << 8) | 0xaa; // VHS[11:8]: 2.7-3.6 V; echo pattern[7:0].
const RCA_MASK: u32 = 0xffff_0000; // R6[31:16], already positioned for CMD arguments.
const R6_ERRORS: u32 = 0b111 << 13; // COM_CRC_ERROR, ILLEGAL_COMMAND, ERROR.
const BUS_WIDTH_4: u32 = 0b10; // ACMD6 argument[1:0].
const CSD_SWITCH_CLASS: u32 = 1 << 30; // CSD[94]: CCC bit 10, in response word 1.
const HIGH_SPEED: u8 = 1; // Function group 1 (access mode), function 1 at 3.3 V.
const CHECK_HIGH_SPEED: u32 = 0x00ff_fff0 | HIGH_SPEED as u32; // Groups 2..6 unchanged.
const SET_HIGH_SPEED: u32 = (1 << 31) | CHECK_HIGH_SPEED;
const SWITCH_STATUS_BYTES: usize = 64;
const R1_ERRORS: u32 = 0xfff9_a008;
const ILLEGAL_COMMAND: u32 = 1 << 22;
const APP_CMD: u32 = 1 << 5;
const READY: u32 = 1 << 8;
const PROGRAMMING: u32 = 7;
const TRAN: u32 = 4;
const OCR_VOLTAGE: u32 = 0x00ff_8000;
const OCR_CCS: u32 = 1 << 30; // Card capacity status in the R3 reply.
const OCR_HCS: u32 = 1 << 30;
const OCR_READY: u32 = 1 << 31;

#[derive(Clone, Copy)]
enum Response {
    None,
    Short,
    Long,
    Busy,
    Ocr,
}

enum Data<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

impl Data<'_> {
    fn is_read(&self) -> bool {
        matches!(self, Self::Read(_))
    }

    fn len(&self) -> usize {
        match self {
            Self::Read(bytes) => bytes.len(),
            Self::Write(bytes) => bytes.len(),
        }
    }
}

/// Exclusive PIO controller; only initialization allocates its outer box.
pub(super) struct Sdhost<R: Registers> {
    io: R,
    clock: PollClock,
    source_hz: u32,
    hcfg: u32,
    rca: u32,
    capacity: u64,
    readonly: bool,
    poisoned: bool,
}

impl<R: Registers> Sdhost<R> {
    /// Reset the controller and negotiate one SDHC/CSD-v2 card from idle.
    /// # Arguments
    /// * `io` - Exclusive SDHOST register owner with a masked platform IRQ.
    /// * `source_hz` - Validated upper source-clock bound across DVFS.
    /// * `allow_high_speed` - Board wiring supports 3.3 V SD High Speed.
    /// * `now` - Advancing monotonic counter, wrapping modulo 2^64.
    /// * `frequency` - Nonzero ticks per second, at most i64::MAX / 5.
    /// # Returns
    /// Ready block owner and upper bound on the negotiated bus clock in Hz.
    /// # Errors
    /// Unsupported parameters/card, I/O protocol failures, or timeout within
    /// five seconds. Caller must satisfy probe's clock/power prerequisites.
    pub(super) fn new(
        io: R,
        source_hz: u32,
        allow_high_speed: bool,
        now: fn() -> u64,
        frequency: u64,
    ) -> Result<(Self, u32), BlockError> {
        let clock = PollClock::new(now, frequency).ok_or(BlockError::Unsupported)?;
        divider(source_hz, IDENTIFICATION_HZ)?;
        let mut device = Self {
            io,
            clock,
            source_hz,
            hcfg: SLOW_CARD | WIDE_INT | BUSY_ENABLE,
            rca: 0,
            capacity: 0,
            readonly: false,
            poisoned: false,
        };
        let init = device.deadline(OPERATION_TIMEOUT)?;
        let bus_hz = device.initialize(allow_high_speed, init)?;
        Ok((device, bus_hz))
    }

    fn deadline(&self, duration: Duration) -> Result<Deadline, BlockError> {
        self.clock.deadline(duration).ok_or(BlockError::Unsupported)
    }

    fn check(&self, local: Deadline, whole: Deadline) -> Result<(), BlockError> {
        if self.clock.expired(&[local, whole]) {
            Err(BlockError::Timeout)
        } else {
            Ok(())
        }
    }

    fn set_clock(&mut self, desired: u32) -> Result<u32, BlockError> {
        let (div, upper_hz) = divider(self.source_hz, desired)?;
        self.io.write(HCFG, self.hcfg);
        self.io.write(CDIV, div);
        // TOUT counts card clocks: 500 ms at the upper SD clock. Lower CORE
        // only lengthens this timeout; the independent counter still bounds it.
        self.io.write(TOUT, upper_hz.div_ceil(2));
        Ok(upper_hz)
    }

    fn initialize(&mut self, allow_high_speed: bool, whole: Deadline) -> Result<u32, BlockError> {
        // Initial takeover of a quiescent host only: gate card power and clear
        // the command, argument and block counters. Recovery never cycles power.
        self.io.write(VDD, POWER_OFF);
        self.io.write(HCFG, self.hcfg);
        self.io.write(CMD, 0);
        self.io.write(ARG, 0);
        self.io.write(HBCT, 0);
        self.io.write(HBLC, 0);
        self.set_clock(IDENTIFICATION_HZ)?;
        // HSTS event/error latches are write-one-to-clear. Set both FIFO thresholds
        // to four words and clear manual FSM controls without changing other EDM bits.
        self.io.write(HSTS, CLEAR_STATUS);
        let edm = self.io.read(EDM);
        self.io
            .write(EDM, (edm & !(THRESHOLDS | FSM_CONTROLS)) | FOUR_WORDS);
        if !self.clock.delay(POWER_SETTLE, whole) {
            return Err(BlockError::Timeout);
        }
        self.io.write(VDD, POWER_ON);
        if !self.clock.delay(POWER_SETTLE, whole) {
            return Err(BlockError::Timeout);
        }
        // CMD0 enters idle without a response; CMD8 checks voltage and echo pattern (R7).
        self.command(CardCommand::GoIdle, 0, Response::None, 0, whole)?;
        if !self.clock.delay(RESET_SETTLE, whole) {
            return Err(BlockError::Timeout);
        }
        let r7 = self.command(CardCommand::SendIfCond, IF_COND, Response::Short, 0, whole)?[0];
        if r7 != IF_COND {
            return Err(BlockError::Unsupported);
        }
        // CMD55 + ACMD41: advertise the voltage window and block-addressing support.
        // Repeat until OCR[31] is ready; require CCS and an overlapping voltage range.
        let power = self.deadline(REQUEST_TIMEOUT)?;
        loop {
            self.check(power, whole)?;
            self.app_prefix(whole)?;
            let ocr = self.command(
                CardCommand::AppSendOpCond,
                OCR_VOLTAGE | OCR_HCS,
                Response::Ocr,
                0,
                whole,
            )?[0];
            if ocr & OCR_READY != 0 {
                if ocr & OCR_CCS == 0 || ocr & OCR_VOLTAGE == 0 {
                    return Err(BlockError::Unsupported);
                }
                break;
            }
            if !self.clock.delay(CARD_POLL_INTERVAL, whole) {
                return Err(BlockError::Timeout);
            }
        }
        // CMD2 identifies the card. CMD3 obtains its relative address; CMD9 reads
        // its CSD for capacity, native block size and write protection.
        self.command(CardCommand::AllSendCid, 0, Response::Long, 0, whole)?;
        let r6 = self.command(CardCommand::SendRelativeAddr, 0, Response::Short, 0, whole)?[0];
        self.rca = r6 & RCA_MASK;
        if self.rca == 0 || r6 & R6_ERRORS != 0 {
            return Err(BlockError::Io);
        }
        let csd = self.command(CardCommand::SendCsd, self.rca, Response::Long, 0, whole)?;
        (self.capacity, self.readonly) = card_geometry(csd)?;
        // Select the addressed card and wait for transfer state before changing width.
        self.r1(CardCommand::SelectCard, self.rca, Response::Busy, 0, whole)?;
        self.wait_ready(whole)?;
        self.app_prefix(whole)?;
        // ACMD6 requests four data lines. Keep one if the card rejects the command.
        let width = self.command(
            CardCommand::SwitchFunction,
            BUS_WIDTH_4,
            Response::Short,
            0,
            whole,
        )?[0];
        if width & R1_ERRORS != ILLEGAL_COMMAND {
            check_r1(width)?;
            self.hcfg |= WIDE_EXT;
        }
        // Apply the matching host bus width and transfer clock, then verify both
        // ends: idle host/FIFO, and card reporting READY_FOR_DATA in TRAN.
        let mut bus_hz = self.set_clock(DEFAULT_SPEED_HZ)?;
        self.wait_idle(true, whole)?;
        self.wait_ready(whole)?;
        if allow_high_speed && csd[1] & CSD_SWITCH_CLASS != 0 {
            let check = self.switch_status(CHECK_HIGH_SPEED, whole)?;
            // Status is MSB first. Group 1 support is [415:400], selection
            // [379:376]. In status version 1, [287:272] also reports busy.
            let bit = 1 << HIGH_SPEED;
            let available = match check[17] {
                0 => true,
                1 => check[29] & bit == 0,
                _ => false,
            };
            if available && check[13] & bit != 0 && check[16] & 0xf == HIGH_SPEED {
                let selected = self.switch_status(SET_HIGH_SPEED, whole)?;
                if selected[16] & 0xf == HIGH_SPEED {
                    // A complete CMD13 at the old rate supplies more than the
                    // eight SD clocks required after the switch data end bit.
                    self.wait_ready(whole)?;
                    bus_hz = self.set_clock(HIGH_SPEED_HZ)?;
                    self.wait_ready(whole)?;
                }
            }
        }
        Ok(bus_hz)
    }

    fn switch_status(
        &mut self,
        arg: u32,
        whole: Deadline,
    ) -> Result<[u8; SWITCH_STATUS_BYTES], BlockError> {
        // Native CMD6 has an R1 reply *and* one short data block; no CMD55.
        let mut status = [0; SWITCH_STATUS_BYTES];
        self.io.write(HBCT, SWITCH_STATUS_BYTES as u32);
        self.io.write(HBLC, 1);
        self.r1(
            CardCommand::SwitchFunction,
            arg,
            Response::Short,
            READ,
            whole,
        )?;
        self.pio(&mut Data::Read(&mut status), SWITCH_STATUS_BYTES, whole)?;
        self.wait_idle(true, whole)?;
        Ok(status)
    }

    fn app_prefix(&mut self, whole: Deadline) -> Result<(), BlockError> {
        if self.r1(CardCommand::AppCmd, self.rca, Response::Short, 0, whole)? & APP_CMD == 0 {
            return Err(BlockError::Io);
        }
        Ok(())
    }

    fn command(
        &mut self,
        index: CardCommand,
        argument: u32,
        response: Response,
        data_flags: u32,
        whole: Deadline,
    ) -> Result<[u32; 4], BlockError> {
        let request = self.deadline(REQUEST_TIMEOUT)?;
        loop {
            self.check(request, whole)?;
            status_error(self.io.read(HSTS))?;
            if self.io.read(CMD) & NEW == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        // Data CRC may complete after the pre-command status read (including
        // across an IRQ). Never erase an unobserved error while submitting STOP
        // or STATUS; only acknowledge event latches here.
        self.io.write(HSTS, BUSY | BLOCK);
        self.io.write(ARG, argument);
        let flags = match response {
            Response::None => NO_RESPONSE,
            Response::Long => LONG_RESPONSE,
            Response::Busy => BUSYWAIT,
            Response::Short | Response::Ocr => 0,
        };
        self.io.write(CMD, NEW | flags | data_flags | index as u32);
        loop {
            self.check(request, whole)?;
            let cmd = self.io.read(CMD);
            let status = self.io.read(HSTS);
            // R3 has no CRC. SDHOST can flag its absent CRC as CRC7/FAIL;
            // ignore only that exact condition, never other errors or FAIL.
            let no_crc = matches!(response, Response::Ocr) && status & ERRORS == CRC7;
            status_error(if no_crc { status & !CRC7 } else { status })?;
            if cmd & NEW == 0 {
                if cmd & FAIL != 0 && !no_crc {
                    return Err(BlockError::Io);
                }
                if no_crc {
                    self.io.write(HSTS, CRC7);
                }
                break;
            }
            core::hint::spin_loop();
        }
        if matches!(response, Response::Busy) {
            loop {
                self.check(request, whole)?;
                let status = self.io.read(HSTS);
                status_error(status)?;
                if status & BUSY != 0 {
                    self.io.write(HSTS, BUSY);
                    break;
                }
                core::hint::spin_loop();
            }
        }
        let mut reply = [0; 4];
        if matches!(response, Response::Long) {
            for (index, word) in reply.iter_mut().enumerate() {
                *word = self.io.read(RSP0 + (3 - index) * 4);
            }
        } else if !matches!(response, Response::None) {
            reply[0] = self.io.read(RSP0);
        }
        Ok(reply)
    }

    fn r1(
        &mut self,
        index: CardCommand,
        argument: u32,
        response: Response,
        data_flags: u32,
        whole: Deadline,
    ) -> Result<u32, BlockError> {
        let reply = self.command(index, argument, response, data_flags, whole)?[0];
        check_r1(reply)?;
        Ok(reply)
    }

    fn wait_ready(&mut self, whole: Deadline) -> Result<(), BlockError> {
        let ready = self.deadline(REQUEST_TIMEOUT)?.within(whole);
        loop {
            self.check(ready, whole)?;
            let status = self.r1(CardCommand::SendStatus, self.rca, Response::Short, 0, ready)?;
            self.check(ready, whole)?;
            let state = (status >> 9) & 0xf; // R1 CURRENT_STATE[12:9].
            if state == TRAN && status & READY != 0 {
                return Ok(());
            }
            if state != TRAN && state != PROGRAMMING {
                return Err(BlockError::Io);
            }
            if !self.clock.delay(CARD_POLL_INTERVAL, ready) {
                return Err(BlockError::Timeout);
            }
        }
    }

    fn wait_idle(&mut self, read: bool, whole: Deadline) -> Result<(), BlockError> {
        let idle = self.deadline(REQUEST_TIMEOUT)?;
        let mut forced = false;
        loop {
            self.check(idle, whole)?;
            status_error(self.io.read(HSTS))?;
            let edm = self.io.read(EDM);
            let state = edm & FSM_MASK;
            if matches!(state, FSM_IDENT | FSM_DATA) {
                return if fifo_words(edm) == 0 {
                    // A final data CRC can latch between the HSTS and EDM reads.
                    status_error(self.io.read(HSTS))
                } else {
                    Err(BlockError::Io)
                };
            }
            // After the requested block count the host can remain waiting for
            // another block. Kick only the matching alternate-idle state, and
            // verify the transition; never bypass READCRC/WRITECRC/programming.
            if !forced && ((read && state == FSM_READ_WAIT) || (!read && state == FSM_WRITE_START1))
            {
                self.io.write(EDM, edm | FORCE_DATA);
                forced = true;
            }
            core::hint::spin_loop();
        }
    }

    fn pio(
        &mut self,
        data: &mut Data<'_>,
        block_size: usize,
        whole: Deadline,
    ) -> Result<(), BlockError> {
        for block in 0..data.len() / block_size {
            let request = self.deadline(REQUEST_TIMEOUT)?;
            let mut offset = block * block_size;
            let end = offset + block_size;
            while offset < end {
                self.check(request, whole)?;
                status_error(self.io.read(HSTS))?;
                let fill = fifo_words(self.io.read(EDM));
                if fill > FIFO_DEPTH {
                    return Err(BlockError::Io);
                }
                let available = if data.is_read() {
                    fill
                } else {
                    FIFO_DEPTH - fill
                } as usize;
                let words = available
                    .min(PIO_BURST_WORDS as usize)
                    .min((end - offset) / 4);
                for _ in 0..words {
                    match data {
                        Data::Read(bytes) => {
                            bytes[offset..offset + 4]
                                .copy_from_slice(&self.io.read(DATA).to_le_bytes());
                        }
                        Data::Write(bytes) => {
                            let mut word = [0; 4];
                            word.copy_from_slice(&bytes[offset..offset + 4]);
                            self.io.write(DATA, u32::from_le_bytes(word));
                        }
                    }
                    offset += 4;
                }
                core::hint::spin_loop();
            }
            // FIFO submission is not card acceptance. Serializing write blocks
            // on BLOCK captures CRC rejection and prevents stopping CMD25 early.
            if !data.is_read() {
                loop {
                    self.check(request, whole)?;
                    let status = self.io.read(HSTS);
                    status_error(status)?;
                    if status & BLOCK != 0 {
                        self.io.write(HSTS, BLOCK);
                        break;
                    }
                    core::hint::spin_loop();
                }
            }
        }
        status_error(self.io.read(HSTS))
    }

    fn transfer(&mut self, sector: u64, mut data: Data<'_>) -> Result<(), BlockError> {
        let blocks = validate_transfer(self.capacity, sector, data.len())?;
        if self.poisoned {
            return Err(BlockError::Poisoned);
        }
        if blocks == 0 {
            return Ok(());
        }
        if !data.is_read() && self.readonly {
            return Err(BlockError::ReadOnly);
        }
        let whole = self.deadline(OPERATION_TIMEOUT)?;
        let result = self.transfer_inner(sector as u32, blocks, &mut data, whole);
        if result.is_err() {
            self.recover(true);
        }
        result
    }

    fn transfer_inner(
        &mut self,
        sector: u32,
        blocks: usize,
        data: &mut Data<'_>,
        whole: Deadline,
    ) -> Result<(), BlockError> {
        self.wait_ready(whole)?;
        self.wait_idle(data.is_read(), whole)?;
        self.io.write(HBCT, SECTOR_SIZE as u32);
        self.io.write(HBLC, blocks as u32);
        // Internal BLOCK/BUSY latches are polled; the GPU IRQ stays masked.
        self.io.write(
            HCFG,
            self.hcfg | if data.is_read() { 0 } else { BLOCK_ENABLE },
        );
        let (index, flags) = match (data.is_read(), blocks > 1) {
            (true, false) => (CardCommand::ReadSingle, READ),
            (true, true) => (CardCommand::ReadMultiple, READ),
            (false, false) => (CardCommand::WriteSingle, WRITE),
            (false, true) => (CardCommand::WriteMultiple, WRITE),
        };
        self.r1(index, sector, Response::Short, flags, whole)?;
        self.pio(data, SECTOR_SIZE, whole)?;
        if blocks > 1 {
            self.r1(CardCommand::StopTransmission, 0, Response::Busy, 0, whole)?;
        }
        self.wait_idle(data.is_read(), whole)?;
        self.wait_ready(whole)?;
        self.io.write(HCFG, self.hcfg);
        Ok(())
    }

    fn recover(&mut self, data_attempted: bool) {
        self.poisoned = true;
        // One bounded best-effort STOP, never reset/CMD0/power cycling or
        // replay. PIO owns no device-visible memory, even if STOP times out.
        if data_attempted
            && self.io.read(CMD) & NEW == 0
            && let Some(recovery) = self.clock.deadline(REQUEST_TIMEOUT)
        {
            self.io.write(HSTS, CLEAR_STATUS);
            let _ = self.r1(
                CardCommand::StopTransmission,
                0,
                Response::Busy,
                0,
                recovery,
            );
        }
        self.io.write(HCFG, self.hcfg & !BUSY_ENABLE);
    }
}

impl<R: Registers + Send> BlockDevice for Sdhost<R> {
    fn capacity_sectors(&self) -> u64 {
        self.capacity
    }

    fn is_read_only(&self) -> bool {
        self.readonly
    }

    fn read_sectors(&mut self, sector: u64, buffer: &mut [u8]) -> Result<(), BlockError> {
        self.transfer(sector, Data::Read(buffer))
    }

    fn write_sectors(&mut self, sector: u64, buffer: &[u8]) -> Result<(), BlockError> {
        self.transfer(sector, Data::Write(buffer))
    }

    fn sync(&mut self) -> Result<(), BlockError> {
        if self.poisoned {
            return Err(BlockError::Poisoned);
        }
        let whole = self.deadline(OPERATION_TIMEOUT)?;
        let result = self.wait_ready(whole);
        if result.is_err() {
            self.recover(false);
        }
        result
    }
}

fn divider(source: u32, desired: u32) -> Result<(u32, u32), BlockError> {
    let divisor = source.div_ceil(desired).max(CDIV_BIAS);
    if source == 0 || divisor > CDIV_MAX + CDIV_BIAS || source / divisor < MIN_IDENTIFICATION_HZ {
        return Err(BlockError::Unsupported);
    }
    Ok((divisor - CDIV_BIAS, source.div_ceil(divisor)))
}

fn card_geometry(csd: [u32; 4]) -> Result<(u64, bool), BlockError> {
    // CSD_STRUCTURE[127:126] = v2 and READ_BL_LEN[83:80] = log2(512).
    if csd[0] >> 30 != 1 || (csd[1] >> 16) & 0xf != 9 {
        return Err(BlockError::Unsupported);
    }
    // C_SIZE[69:48] counts 512 KiB units minus one (1024 sectors each).
    // PERM_WRITE_PROTECT and TMP_WRITE_PROTECT occupy bits 13:12.
    let size = ((csd[1] & 0x3f) << 16) | (csd[2] >> 16);
    Ok(((u64::from(size) + 1) * 1024, csd[3] & (3 << 12) != 0))
}

fn check_r1(status: u32) -> Result<(), BlockError> {
    if status & R1_ERRORS != 0 {
        Err(BlockError::Io)
    } else {
        Ok(())
    }
}

fn status_error(status: u32) -> Result<(), BlockError> {
    if status & (RW_TIMEOUT | CMD_TIMEOUT) != 0 {
        Err(BlockError::Timeout)
    } else if status & ERRORS != 0 {
        Err(BlockError::Io)
    } else {
        Ok(())
    }
}

#[cfg(test)]
#[path = "protocol/tests.rs"]
mod tests;

//! Device simulation core: CANopen NMT/SDO/PDO, CiA 402 state machine and a
//! simple motion model for the Nanotec PD4-C6018L4204-E-08.

use std::time::Duration;

use crate::can::CanMessage;
use crate::od::{
    Access, DEVICE_NAME_DEFAULT, DEVICE_TYPE_PD4_C6018, DataType, ObjectDictionary, OdEntry, PdoSet,
};

const CANOPEN_SYNC_ID: u16 = 0x080;
const SDO_TX_BASE: u16 = 0x580;
const SDO_RX_BASE: u16 = 0x600;
const NMT_ERROR_BASE: u16 = 0x080;
const HEARTBEAT_BASE: u16 = 0x700;

const SDO_ABORT_TOGGLE: u32 = 0x0503_0000;
const SDO_ABORT_BAD_COMMAND: u32 = 0x0504_0001;
const SDO_ABORT_UNSUPPORTED_ACCESS: u32 = 0x0601_0000;
const SDO_ABORT_READ_ONLY: u32 = 0x0601_0002;
const SDO_ABORT_NO_OBJECT: u32 = 0x0602_0000;
const SDO_ABORT_CANNOT_MAP: u32 = 0x0604_0041;
const SDO_ABORT_MAP_TOO_LARGE: u32 = 0x0604_0042;
const SDO_ABORT_TOO_LONG: u32 = 0x0607_0012;
const SDO_ABORT_NO_SUBINDEX: u32 = 0x0609_0011;
const SDO_ABORT_VALUE_RANGE: u32 = 0x0609_0031;
const SDO_ABORT_WRONG_STATE: u32 = 0x0800_0022;

const STATUS_REMOTE: u16 = 1 << 9;

/// Configuration of one simulated drive.
#[derive(Clone, Debug)]
pub struct Pd4Config {
    pub node_id: u8,
    pub device_name: String,
    pub device_type: u32,
    pub product_code: u32,
    /// Simulated duration of a homing operation.
    pub homing_duration: Duration,
    /// Conversion from profile velocity / velocity target units into encoder
    /// counts per second. The PD4 default speed unit is rpm and the default
    /// position unit is 3600 counts/rev, which gives 60 counts/s per rpm.
    pub velocity_scale: i32,
    /// Send a `0x700+node` NMT state frame whenever the NMT state changes.
    /// This makes NMT transitions observable even with producer heartbeat
    /// disabled (0x1017 = 0), matching the behaviour expected by the drivers
    /// in this workspace.
    pub nmt_state_notifications: bool,
}

impl Default for Pd4Config {
    fn default() -> Self {
        Self {
            node_id: 1,
            device_name: DEVICE_NAME_DEFAULT.to_owned(),
            device_type: DEVICE_TYPE_PD4_C6018,
            product_code: 0x0000_00BB,
            homing_duration: Duration::from_millis(25),
            velocity_scale: 60,
            nmt_state_notifications: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NmtState {
    Bootup,
    Stopped,
    PreOperational,
    Operational,
}

impl NmtState {
    pub fn wire_code(self) -> u8 {
        match self {
            NmtState::Bootup => 0x00,
            NmtState::Stopped => 0x04,
            NmtState::PreOperational => 0x7F,
            NmtState::Operational => 0x05,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cia402State {
    NotReadyToSwitchOn,
    SwitchOnDisabled,
    ReadyToSwitchOn,
    SwitchedOn,
    OperationEnabled,
    QuickStopActive,
    FaultReactionActive,
    Fault,
}

impl Cia402State {
    pub fn status_bits(self) -> u16 {
        match self {
            Cia402State::NotReadyToSwitchOn => 0x0000,
            Cia402State::SwitchOnDisabled => 0x0040,
            Cia402State::ReadyToSwitchOn => 0x0031,
            Cia402State::SwitchedOn => 0x0033,
            Cia402State::OperationEnabled => 0x0037,
            Cia402State::QuickStopActive => 0x0007,
            Cia402State::FaultReactionActive => 0x000F,
            Cia402State::Fault => 0x0008,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct PpState {
    active: bool,
    target: i32,
    last_target: i32,
    reached: bool,
    ack: bool,
}

#[derive(Clone, Debug, Default)]
struct HomingState {
    active: bool,
    started_at: Option<Duration>,
    at_home: bool,
    completed: bool,
    error: bool,
}

#[derive(Clone, Debug, Default)]
struct TorqueState {
    reached: bool,
    limit_exceeded: bool,
}

#[derive(Clone, Debug, Default)]
struct TpdoRuntime {
    last_payload: Option<Vec<u8>>,
    last_sent: Option<Duration>,
    sync_count: u32,
}

struct SegmentedUpload {
    data: Vec<u8>,
    offset: usize,
}

struct SegmentedDownload {
    index: u16,
    sub: u8,
    size: usize,
    data: Vec<u8>,
    toggle: bool,
}

pub struct Pd4Drive {
    config: Pd4Config,
    od: ObjectDictionary,
    rpdo: PdoSet,
    tpdo: PdoSet,
    outbox: Vec<CanMessage>,

    nmt_state: NmtState,
    heartbeat_next: Option<Duration>,
    guard_toggle: bool,

    sdo_upload: Option<SegmentedUpload>,
    sdo_download: Option<SegmentedDownload>,

    state: Cia402State,
    prev_cw: u16,
    active_mode: i8,

    position: i32,
    velocity: i32,
    torque_actual: i16,
    pp: PpState,
    homing: HomingState,
    torque: TorqueState,
    pv_target: i32,
    pv_reached: bool,

    last_60ff: i32,
    last_6042: i16,

    rpdo_sync_pending: [Option<[u8; 8]>; 8],
    tpdo_runtime: [TpdoRuntime; 8],

    sync_counter: u32,
    last_tick: Option<Duration>,
}

impl Pd4Drive {
    pub fn new(config: Pd4Config) -> Self {
        assert!(
            (1..=127).contains(&config.node_id),
            "CANopen node id must be in 1..=127"
        );

        let mut od = ObjectDictionary::pd4_c6018(&config.device_name);
        od.set_u32(0x1000, 0, config.device_type);
        od.set_u32(0x1018, 2, config.product_code);
        od.set_u8(0x2009, 0, config.node_id);

        let rpdo = PdoSet::rpdo_defaults(config.node_id);
        let tpdo = PdoSet::tpdo_defaults(config.node_id);

        let mut drive = Self {
            config,
            od,
            rpdo,
            tpdo,
            outbox: Vec::new(),
            nmt_state: NmtState::PreOperational,
            heartbeat_next: None,
            guard_toggle: false,
            sdo_upload: None,
            sdo_download: None,
            state: Cia402State::SwitchOnDisabled,
            prev_cw: 0,
            active_mode: 0,
            position: 0,
            velocity: 0,
            torque_actual: 0,
            pp: PpState::default(),
            homing: HomingState::default(),
            torque: TorqueState::default(),
            pv_target: 0,
            pv_reached: false,
            last_60ff: 0,
            last_6042: 200,
            rpdo_sync_pending: std::array::from_fn(|_| None),
            tpdo_runtime: std::array::from_fn(|_| TpdoRuntime::default()),
            sync_counter: 0,
            last_tick: None,
        };
        drive.refresh_dynamic_od();
        drive.push_state_frame(NmtState::Bootup);
        drive
    }

    pub fn config(&self) -> &Pd4Config {
        &self.config
    }

    pub fn nmt_state(&self) -> NmtState {
        self.nmt_state
    }

    pub fn cia402_state(&self) -> Cia402State {
        self.state
    }

    pub fn statusword(&self) -> u16 {
        self.od.u16(0x6041, 0)
    }

    pub fn position(&self) -> i32 {
        self.position
    }

    pub fn velocity(&self) -> i32 {
        self.velocity
    }

    pub fn torque_actual(&self) -> i16 {
        self.torque_actual
    }

    pub fn od(&self) -> &ObjectDictionary {
        &self.od
    }

    pub fn take_outputs(&mut self) -> Vec<CanMessage> {
        std::mem::take(&mut self.outbox)
    }

    /// Handle one received CAN frame, advance the simulation to `now` and
    /// return all frames the simulator wants to transmit.
    pub fn process_frame(&mut self, frame: &CanMessage, now: Duration) -> Vec<CanMessage> {
        self.dispatch(frame, now);
        self.tick_internal(now);
        self.take_outputs()
    }

    /// Advance timers/motion and emit due heartbeats / TPDOs. `now` is a
    /// monotonic timestamp relative to simulator start.
    pub fn tick(&mut self, now: Duration) -> Vec<CanMessage> {
        self.tick_internal(now);
        self.take_outputs()
    }

    fn tick_internal(&mut self, now: Duration) {
        let dt = self
            .last_tick
            .map(|last| now.saturating_sub(last).as_secs_f64())
            .unwrap_or(0.0);
        self.last_tick = Some(now);

        self.advance_motion(dt, now);
        self.refresh_dynamic_od();
        self.process_heartbeat(now);
        self.process_async_tpdos(now);
    }

    fn dispatch(&mut self, frame: &CanMessage, now: Duration) {
        if frame.is_rtr() {
            self.handle_rtr(frame, now);
            return;
        }

        let node = self.config.node_id;
        match frame.id {
            0x000 => self.handle_nmt(frame, now),
            CANOPEN_SYNC_ID => self.handle_sync(frame, now),
            id if id == SDO_RX_BASE + node as u16 => {
                if self.nmt_state != NmtState::Stopped {
                    self.handle_sdo(frame, now);
                }
            }
            id => self.handle_rpdo_frame(id, frame, now),
        }
    }

    fn handle_rtr(&mut self, frame: &CanMessage, now: Duration) {
        let node = self.config.node_id;
        if frame.id == HEARTBEAT_BASE + node as u16 {
            if self.od.u16(0x1017, 0) == 0 && self.nmt_state != NmtState::Bootup {
                let state = self.nmt_state.wire_code() & 0x7F;
                let toggle = if self.guard_toggle { 0x80 } else { 0x00 };
                self.guard_toggle = !self.guard_toggle;
                self.outbox
                    .push(CanMessage::data(frame.id, &[state | toggle]));
            }
            return;
        }

        if self.nmt_state != NmtState::Operational {
            return;
        }
        for i in 0..8 {
            let comm = self.tpdo.comms[i];
            if comm.is_valid()
                && comm.can_id() == frame.id
                && comm.is_rtr_only()
                && self.tpdo.maps[i].count > 0
            {
                self.send_tpdo(i, now);
                break;
            }
        }
    }

    fn handle_nmt(&mut self, frame: &CanMessage, now: Duration) {
        let payload = frame.payload();
        if payload.len() < 2 {
            return;
        }
        let command = payload[0];
        let target = payload[1];
        if target != 0 && target != self.config.node_id {
            return;
        }

        match command {
            0x01 => self.set_nmt_state(NmtState::Operational, now),
            0x02 => self.set_nmt_state(NmtState::Stopped, now),
            0x80 => self.set_nmt_state(NmtState::PreOperational, now),
            0x81 => {
                // Reset node: reset application and communication objects.
                self.od.reset(&self.config.device_name);
                self.od.set_u32(0x1000, 0, self.config.device_type);
                self.od.set_u32(0x1018, 2, self.config.product_code);
                self.od.set_u8(0x2009, 0, self.config.node_id);
                self.reset_communication_state();
                self.reset_application_state();
                self.nmt_state = NmtState::PreOperational;
                self.heartbeat_next = None;
                self.push_state_frame(NmtState::Bootup);
                if self.config.nmt_state_notifications {
                    self.push_state_frame(NmtState::PreOperational);
                }
            }
            0x82 => {
                // Reset communication: keep application parameters, restore
                // communication defaults.
                self.reset_communication_state();
                self.nmt_state = NmtState::PreOperational;
                self.heartbeat_next = None;
                self.push_state_frame(NmtState::Bootup);
                if self.config.nmt_state_notifications {
                    self.push_state_frame(NmtState::PreOperational);
                }
            }
            _ => {}
        }
    }

    fn reset_communication_state(&mut self) {
        let node = self.config.node_id;
        self.rpdo = PdoSet::rpdo_defaults(node);
        self.tpdo = PdoSet::tpdo_defaults(node);
        self.od.set_u16(0x1017, 0, 0);
        self.od.set_u32(0x1005, 0, 0x80);
        self.sdo_upload = None;
        self.sdo_download = None;
        self.rpdo_sync_pending = std::array::from_fn(|_| None);
        self.tpdo_runtime = std::array::from_fn(|_| TpdoRuntime::default());
        self.sync_counter = 0;
        self.heartbeat_next = None;
    }

    fn reset_application_state(&mut self) {
        self.state = Cia402State::SwitchOnDisabled;
        self.prev_cw = 0;
        self.active_mode = 0;
        self.position = 0;
        self.velocity = 0;
        self.torque_actual = 0;
        self.pp = PpState::default();
        self.homing = HomingState::default();
        self.torque = TorqueState::default();
        self.pv_target = 0;
        self.pv_reached = false;
        self.last_60ff = 0;
        self.last_6042 = self.od.i16(0x6042, 0);
        self.refresh_dynamic_od();
    }

    fn set_nmt_state(&mut self, new_state: NmtState, now: Duration) {
        let changed = self.nmt_state != new_state;
        self.nmt_state = new_state;

        if new_state == NmtState::Operational {
            for runtime in &mut self.tpdo_runtime {
                runtime.last_payload = None;
                runtime.last_sent = None;
                runtime.sync_count = 0;
            }
            self.heartbeat_next = None;
        } else {
            self.rpdo_sync_pending = std::array::from_fn(|_| None);
        }

        if new_state == NmtState::PreOperational || new_state == NmtState::Stopped {
            self.velocity = 0;
        }

        // Notify the bus even when the state did not change: the drivers in
        // this workspace use the NMT monitor frame as an acknowledgement.
        if self.config.nmt_state_notifications && (changed || new_state != NmtState::Bootup) {
            self.push_state_frame(new_state);
        }
        if new_state == NmtState::Operational {
            // TPDOs are transmitted on the next tick; do nothing else here.
            let _ = now;
        }
    }

    fn push_state_frame(&mut self, state: NmtState) {
        let id = HEARTBEAT_BASE + self.config.node_id as u16;
        self.outbox.push(CanMessage::data(id, &[state.wire_code()]));
    }

    fn process_heartbeat(&mut self, now: Duration) {
        let period_ms = self.od.u16(0x1017, 0) as u64;
        if period_ms == 0 {
            self.heartbeat_next = None;
            return;
        }
        let period = Duration::from_millis(period_ms);
        match self.heartbeat_next {
            None => self.heartbeat_next = Some(now + period),
            Some(next) if now >= next => {
                self.push_state_frame(self.nmt_state);
                let mut next = next + period;
                if next <= now {
                    next = now + period;
                }
                self.heartbeat_next = Some(next);
            }
            Some(_) => {}
        }
    }

    fn handle_sync(&mut self, frame: &CanMessage, now: Duration) {
        if self.nmt_state != NmtState::Operational {
            return;
        }

        // SYNC makes previously buffered synchronous RPDOs valid.
        let pending = std::mem::replace(&mut self.rpdo_sync_pending, std::array::from_fn(|_| None));
        let mut wrote_any = false;
        for (i, data) in pending.into_iter().enumerate() {
            if let Some(data) = data {
                self.apply_rpdo_data(i, &data, now);
                wrote_any = true;
            }
        }
        if wrote_any {
            self.post_od_update(now);
        }
        self.refresh_dynamic_od();

        self.sync_counter = self.sync_counter.wrapping_add(1);
        // Optional 1-byte sync counter from the master is not required by the
        // PD4 in the used configuration; keep the internal counter regardless.
        let _ = frame;

        for i in 0..8 {
            let comm = self.tpdo.comms[i];
            if !comm.is_valid()
                || !comm.is_sync()
                || comm.is_rtr_only()
                || self.tpdo.maps[i].count == 0
            {
                continue;
            }
            let n = comm.transmission_type.max(1) as u32;
            self.tpdo_runtime[i].sync_count = self.tpdo_runtime[i].sync_count.wrapping_add(1);
            if self.tpdo_runtime[i].sync_count >= n {
                self.tpdo_runtime[i].sync_count = 0;
                self.send_tpdo(i, now);
            }
        }
    }

    fn handle_rpdo_frame(&mut self, id: u16, frame: &CanMessage, now: Duration) {
        if self.nmt_state != NmtState::Operational {
            return;
        }

        for i in 0..8 {
            let comm = self.rpdo.comms[i];
            if !comm.is_valid() || comm.can_id() != id || self.rpdo.maps[i].count == 0 {
                continue;
            }

            if comm.is_sync() {
                self.rpdo_sync_pending[i] = Some(frame.data);
            } else {
                self.apply_rpdo_data(i, &frame.data, now);
                self.post_od_update(now);
            }
            return;
        }
    }

    fn apply_rpdo_data(&mut self, pdo_idx: usize, data: &[u8; 8], _now: Duration) {
        let map = self.rpdo.maps[pdo_idx];
        let mut bit_offset = 0usize;

        for entry in map.entries.iter().take(map.count as usize).take(8) {
            let index = ((entry >> 16) & 0xFFFF) as u16;
            let sub = ((entry >> 8) & 0xFF) as u8;
            let bits = (entry & 0xFF) as usize;
            let raw = read_bits(data, bit_offset, bits);
            bit_offset += bits;

            if (0x0002..=0x0007).contains(&index) {
                continue; // dummy mapping entry
            }
            if let Some(od_entry) = self.od.get_mut(index, sub) {
                od_entry.set_raw(raw);
            }
        }
    }

    fn handle_sdo(&mut self, frame: &CanMessage, now: Duration) {
        let data = &frame.data;
        let cmd = data[0];
        let ccs = (cmd >> 5) & 0x07;

        if cmd == 0x80 {
            self.sdo_upload = None;
            self.sdo_download = None;
            return;
        }

        match ccs {
            2 => self.sdo_init_upload(data),
            1 => {
                if cmd & 0x02 != 0 {
                    self.sdo_download_expedited(data, now);
                } else {
                    self.sdo_download_init(data);
                }
            }
            3 => self.sdo_upload_segment(cmd),
            0 => self.sdo_download_segment(cmd, data, now),
            _ => self.sdo_abort(0, 0, SDO_ABORT_BAD_COMMAND),
        }
    }

    fn sdo_init_upload(&mut self, data: &[u8; 8]) {
        let index = u16::from_le_bytes([data[1], data[2]]);
        let sub = data[3];

        match self.read_sdo_value(index, sub) {
            Ok(bytes) => {
                if bytes.len() <= 4 {
                    let mut response = [0u8; 8];
                    response[0] = match bytes.len() {
                        1 => 0x4F,
                        2 => 0x4B,
                        3 => 0x47,
                        _ => 0x43,
                    };
                    response[1..3].copy_from_slice(&index.to_le_bytes());
                    response[3] = sub;
                    response[4..4 + bytes.len()].copy_from_slice(&bytes);
                    self.push_sdo(response);
                } else {
                    let mut response = [0u8; 8];
                    response[0] = 0x41; // segmented upload, size indicated
                    response[1..3].copy_from_slice(&index.to_le_bytes());
                    response[3] = sub;
                    response[4..8].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                    self.push_sdo(response);
                    self.sdo_upload = Some(SegmentedUpload {
                        data: bytes,
                        offset: 0,
                    });
                }
            }
            Err(code) => self.sdo_abort(index, sub, code),
        }
    }

    fn sdo_download_expedited(&mut self, data: &[u8; 8], now: Duration) {
        let index = u16::from_le_bytes([data[1], data[2]]);
        let sub = data[3];
        let unused = ((data[0] >> 2) & 0x03) as usize;
        let len = 4usize.saturating_sub(unused).max(1);

        if let Err(code) = self.validate_sdo_write_target(index, sub) {
            self.sdo_abort(index, sub, code);
            return;
        }
        let payload = &data[4..4 + len];
        match self.write_sdo_entry(index, sub, payload) {
            Ok(()) => {
                self.post_od_update(now);
                let mut response = [0u8; 8];
                response[0] = 0x60;
                response[1..3].copy_from_slice(&index.to_le_bytes());
                response[3] = sub;
                self.push_sdo(response);
            }
            Err(code) => self.sdo_abort(index, sub, code),
        }
    }

    fn sdo_download_init(&mut self, data: &[u8; 8]) {
        let index = u16::from_le_bytes([data[1], data[2]]);
        let sub = data[3];
        let size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;

        if size > 65536 {
            self.sdo_abort(index, sub, SDO_ABORT_TOO_LONG);
            return;
        }
        if let Err(code) = self.validate_sdo_write_target(index, sub) {
            self.sdo_abort(index, sub, code);
            return;
        }

        self.sdo_download = Some(SegmentedDownload {
            index,
            sub,
            size,
            data: Vec::with_capacity(size),
            toggle: false,
        });
        let mut response = [0u8; 8];
        response[0] = 0x60;
        response[1..3].copy_from_slice(&index.to_le_bytes());
        response[3] = sub;
        self.push_sdo(response);
    }

    fn sdo_upload_segment(&mut self, cmd: u8) {
        let Some(mut upload) = self.sdo_upload.take() else {
            self.sdo_abort(0, 0, SDO_ABORT_BAD_COMMAND);
            return;
        };

        let toggle = cmd & 0x10 != 0;
        let remaining = upload.data.len().saturating_sub(upload.offset);
        let chunk_len = remaining.min(7);
        let last = upload.offset + chunk_len >= upload.data.len();
        let unused = 7 - chunk_len;

        let mut response = [0u8; 8];
        response[0] = (if toggle { 0x10 } else { 0x00 })
            | ((unused as u8) << 1)
            | if last { 0x01 } else { 0x00 };
        response[1..1 + chunk_len]
            .copy_from_slice(&upload.data[upload.offset..upload.offset + chunk_len]);
        upload.offset += chunk_len;
        if !last {
            self.sdo_upload = Some(upload);
        }
        self.push_sdo(response);
    }

    fn sdo_download_segment(&mut self, cmd: u8, data: &[u8; 8], now: Duration) {
        let Some(mut download) = self.sdo_download.take() else {
            self.sdo_abort(0, 0, SDO_ABORT_BAD_COMMAND);
            return;
        };

        let toggle = cmd & 0x10 != 0;
        if toggle != download.toggle {
            self.sdo_abort(download.index, download.sub, SDO_ABORT_TOGGLE);
            return;
        }
        let unused = ((cmd >> 1) & 0x07) as usize;
        let chunk_len = 7usize.saturating_sub(unused).max(1);
        let end = (1 + chunk_len).min(8);
        download.data.extend_from_slice(&data[1..end]);
        download.toggle = !download.toggle;

        if download.data.len() >= download.size {
            let bytes = &download.data[..download.size];
            match self.write_sdo_entry(download.index, download.sub, bytes) {
                Ok(()) => {
                    self.post_od_update(now);
                    let mut response = [0u8; 8];
                    response[0] = 0x20 | if toggle { 0x10 } else { 0x00 };
                    self.push_sdo(response);
                }
                Err(code) => self.sdo_abort(download.index, download.sub, code),
            }
        } else {
            let mut response = [0u8; 8];
            response[0] = 0x20 | if toggle { 0x10 } else { 0x00 };
            self.push_sdo(response);
            self.sdo_download = Some(download);
        }
    }

    fn push_sdo(&mut self, data: [u8; 8]) {
        let id = SDO_TX_BASE + self.config.node_id as u16;
        self.outbox.push(CanMessage::data(id, &data));
    }

    fn sdo_abort(&mut self, index: u16, sub: u8, code: u32) {
        let mut response = [0u8; 8];
        response[0] = 0x80;
        response[1..3].copy_from_slice(&index.to_le_bytes());
        response[3] = sub;
        response[4..8].copy_from_slice(&code.to_le_bytes());
        self.push_sdo(response);
    }

    fn pdo_family(index: u16) -> Option<(bool, usize, bool)> {
        match index {
            0x1400..=0x1407 => Some((true, (index - 0x1400) as usize, false)),
            0x1600..=0x1607 => Some((true, (index - 0x1600) as usize, true)),
            0x1800..=0x1807 => Some((false, (index - 0x1800) as usize, false)),
            0x1A00..=0x1A07 => Some((false, (index - 0x1A00) as usize, true)),
            _ => None,
        }
    }

    fn read_sdo_value(&self, index: u16, sub: u8) -> Result<Vec<u8>, u32> {
        if let Some((is_rpdo, pdo_idx, is_map)) = Self::pdo_family(index) {
            if is_map {
                let maps = if is_rpdo {
                    &self.rpdo.maps
                } else {
                    &self.tpdo.maps
                };
                let map = &maps[pdo_idx];
                return match sub {
                    0 => Ok(vec![map.count]),
                    1..=8 => Ok(map.entries[sub as usize - 1].to_le_bytes().to_vec()),
                    _ => Err(SDO_ABORT_NO_SUBINDEX),
                };
            }

            let comms = if is_rpdo {
                &self.rpdo.comms
            } else {
                &self.tpdo.comms
            };
            let comm = &comms[pdo_idx];
            return if is_rpdo {
                match sub {
                    0 => Ok(vec![2]),
                    1 => Ok(comm.cob_id.to_le_bytes().to_vec()),
                    2 => Ok(vec![comm.transmission_type]),
                    _ => Err(SDO_ABORT_NO_SUBINDEX),
                }
            } else {
                match sub {
                    0 => Ok(vec![6]),
                    1 => Ok(comm.cob_id.to_le_bytes().to_vec()),
                    2 => Ok(vec![comm.transmission_type]),
                    3 => Ok(comm.inhibit_time.to_le_bytes().to_vec()),
                    4 => Ok(vec![0]),
                    5 => Ok(comm.event_timer.to_le_bytes().to_vec()),
                    6 => Ok(vec![comm.sync_start]),
                    _ => Err(SDO_ABORT_NO_SUBINDEX),
                }
            };
        }

        let Some(entry) = self.od.get(index, sub) else {
            return Err(if self.od.contains_index(index) {
                SDO_ABORT_NO_SUBINDEX
            } else {
                SDO_ABORT_NO_OBJECT
            });
        };
        if entry.access == Access::WriteOnly {
            return Err(SDO_ABORT_UNSUPPORTED_ACCESS);
        }
        Ok(entry.data.clone())
    }

    fn validate_sdo_write_target(&self, index: u16, sub: u8) -> Result<(), u32> {
        if let Some((is_rpdo, _, is_map)) = Self::pdo_family(index) {
            if self.nmt_state == NmtState::Operational {
                return Err(SDO_ABORT_WRONG_STATE);
            }
            if !is_map && sub == 0 {
                return Err(SDO_ABORT_READ_ONLY);
            }
            let valid_sub = if is_map {
                sub <= 8
            } else if is_rpdo {
                matches!(sub, 0..=2)
            } else {
                matches!(sub, 0..=6)
            };
            return if valid_sub {
                Ok(())
            } else {
                Err(SDO_ABORT_NO_SUBINDEX)
            };
        }

        let Some(entry) = self.od.get(index, sub) else {
            return Err(if self.od.contains_index(index) {
                SDO_ABORT_NO_SUBINDEX
            } else {
                SDO_ABORT_NO_OBJECT
            });
        };
        if entry.access == Access::ReadOnly {
            return Err(SDO_ABORT_READ_ONLY);
        }
        Ok(())
    }

    fn write_sdo_entry(&mut self, index: u16, sub: u8, bytes: &[u8]) -> Result<(), u32> {
        if let Some((is_rpdo, pdo_idx, is_map)) = Self::pdo_family(index) {
            return self.write_pdo_param(is_rpdo, pdo_idx, is_map, sub, bytes);
        }

        if index == 0x6060 && sub == 0 {
            let mode = bytes.first().copied().unwrap_or(0) as i8;
            if !valid_operation_mode(mode) {
                return Err(SDO_ABORT_VALUE_RANGE);
            }
        }

        let Some(entry) = self.od.get_mut(index, sub) else {
            return Err(if self.od.contains_index(index) {
                SDO_ABORT_NO_SUBINDEX
            } else {
                SDO_ABORT_NO_OBJECT
            });
        };
        if entry.access == Access::ReadOnly {
            return Err(SDO_ABORT_READ_ONLY);
        }

        entry.set_bytes(bytes);
        Ok(())
    }

    fn write_pdo_param(
        &mut self,
        is_rpdo: bool,
        pdo_idx: usize,
        is_map: bool,
        sub: u8,
        bytes: &[u8],
    ) -> Result<(), u32> {
        if self.nmt_state == NmtState::Operational {
            return Err(SDO_ABORT_WRONG_STATE);
        }

        let raw = bytes_to_u64(bytes);
        if is_map {
            if sub == 0 {
                let count = raw as u8;
                if count > 8 {
                    return Err(SDO_ABORT_VALUE_RANGE);
                }
                self.validate_mapping(is_rpdo, pdo_idx, count)?;
                if is_rpdo {
                    self.rpdo.maps[pdo_idx].count = count;
                } else {
                    self.tpdo.maps[pdo_idx].count = count;
                    self.tpdo_runtime[pdo_idx].last_payload = None;
                }
                return Ok(());
            }
            if (1..=8).contains(&sub) {
                let entry = raw as u32;
                self.validate_mapping_entry(is_rpdo, entry)?;
                if is_rpdo {
                    self.rpdo.maps[pdo_idx].entries[sub as usize - 1] = entry;
                } else {
                    self.tpdo.maps[pdo_idx].entries[sub as usize - 1] = entry;
                    self.tpdo_runtime[pdo_idx].last_payload = None;
                }
                return Ok(());
            }
            return Err(SDO_ABORT_NO_SUBINDEX);
        }

        if is_rpdo {
            let comm = &mut self.rpdo.comms[pdo_idx];
            match sub {
                0 => Err(SDO_ABORT_READ_ONLY),
                1 => {
                    comm.cob_id = raw as u32;
                    Ok(())
                }
                2 => {
                    comm.transmission_type = raw as u8;
                    Ok(())
                }
                _ => Err(SDO_ABORT_NO_SUBINDEX),
            }
        } else {
            let comm = &mut self.tpdo.comms[pdo_idx];
            match sub {
                0 => Err(SDO_ABORT_READ_ONLY),
                1 => {
                    comm.cob_id = raw as u32;
                    self.tpdo_runtime[pdo_idx].last_payload = None;
                    Ok(())
                }
                2 => {
                    comm.transmission_type = raw as u8;
                    self.tpdo_runtime[pdo_idx].last_payload = None;
                    self.tpdo_runtime[pdo_idx].sync_count = 0;
                    Ok(())
                }
                3 => {
                    comm.inhibit_time = raw as u16;
                    Ok(())
                }
                4 => Ok(()),
                5 => {
                    comm.event_timer = raw as u16;
                    Ok(())
                }
                6 => {
                    comm.sync_start = raw as u8;
                    Ok(())
                }
                _ => Err(SDO_ABORT_NO_SUBINDEX),
            }
        }
    }

    fn validate_mapping(&self, is_rpdo: bool, pdo_idx: usize, count: u8) -> Result<(), u32> {
        let maps = if is_rpdo {
            &self.rpdo.maps
        } else {
            &self.tpdo.maps
        };
        let map = &maps[pdo_idx];
        let mut total_bits = 0u32;
        for entry in map.entries.iter().take(count as usize) {
            if *entry == 0 {
                continue;
            }
            self.validate_mapping_entry(is_rpdo, *entry)?;
            total_bits = total_bits.saturating_add(entry & 0xFF);
        }
        if total_bits > 64 {
            return Err(SDO_ABORT_MAP_TOO_LARGE);
        }
        Ok(())
    }

    fn validate_mapping_entry(&self, is_rpdo: bool, entry: u32) -> Result<(), u32> {
        if entry == 0 {
            return Ok(());
        }
        let bits = (entry & 0xFF) as usize;
        let sub = ((entry >> 8) & 0xFF) as u8;
        let index = ((entry >> 16) & 0xFFFF) as u16;

        if bits == 0 || bits > 64 {
            return Err(SDO_ABORT_CANNOT_MAP);
        }
        if (0x0002..=0x0007).contains(&index) {
            let dummy_bits = match index {
                0x0002 | 0x0005 => 8,
                0x0003 | 0x0006 => 16,
                0x0004 | 0x0007 => 32,
                _ => return Err(SDO_ABORT_CANNOT_MAP),
            };
            if bits > dummy_bits {
                return Err(SDO_ABORT_MAP_TOO_LARGE);
            }
            return Ok(());
        }

        let Some(od_entry) = self.od.get(index, sub) else {
            return Err(SDO_ABORT_CANNOT_MAP);
        };
        if od_entry.data_type == DataType::VisibleString {
            return Err(SDO_ABORT_CANNOT_MAP);
        }
        if is_rpdo && od_entry.access == Access::ReadOnly {
            return Err(SDO_ABORT_CANNOT_MAP);
        }
        if !is_rpdo && od_entry.access == Access::WriteOnly {
            return Err(SDO_ABORT_CANNOT_MAP);
        }
        let dir_ok = if is_rpdo {
            od_entry.pdo.allows_rpdo()
        } else {
            od_entry.pdo.allows_tpdo()
        };
        if !dir_ok {
            return Err(SDO_ABORT_CANNOT_MAP);
        }
        if let Some(size) = od_entry.data_type.size()
            && bits > size * 8
        {
            return Err(SDO_ABORT_MAP_TOO_LARGE);
        }
        Ok(())
    }

    fn post_od_update(&mut self, now: Duration) {
        let requested_mode = self.od.i8(0x6060, 0);
        if requested_mode != self.active_mode {
            if valid_operation_mode(requested_mode) {
                self.active_mode = requested_mode;
                self.od.set_i8(0x6061, 0, requested_mode);
                self.on_mode_change();
            } else {
                self.od.set_i8(0x6060, 0, self.active_mode);
            }
        }

        let cur_60ff = self.od.i32(0x60FF, 0);
        if cur_60ff != self.last_60ff {
            self.pv_target = cur_60ff;
        }
        self.last_60ff = cur_60ff;

        let cur_6042 = self.od.i16(0x6042, 0);
        if cur_6042 != self.last_6042 {
            self.pv_target = cur_6042 as i32;
        }
        self.last_6042 = cur_6042;

        let cw = self.od.u16(0x6040, 0);
        if cw != self.prev_cw {
            self.process_controlword(cw, now);
            self.prev_cw = cw;
        }
        self.refresh_dynamic_od();
    }

    fn on_mode_change(&mut self) {
        self.velocity = 0;
        self.torque_actual = 0;
        self.pp.active = false;
        self.pp.reached = false;
        self.pp.ack = false;
        self.pp.last_target = self.position;
        self.homing.active = false;
        self.homing.started_at = None;
        self.homing.at_home = false;
        self.homing.completed = false;
        self.homing.error = false;
        self.torque = TorqueState::default();
        self.pv_reached = false;
        // Re-arm operation-mode-specific controlword edges (bit 4) when the
        // drive changes mode with bit 4 already high.
        self.prev_cw &= !(1 << 4);
    }

    fn process_controlword(&mut self, cw: u16, now: Duration) {
        let old = self.prev_cw;

        if matches!(
            self.state,
            Cia402State::Fault | Cia402State::FaultReactionActive
        ) {
            let reset_rising = cw & (1 << 7) != 0 && old & (1 << 7) == 0;
            if reset_rising {
                self.od.set_u8(0x1001, 0, 0);
                self.transition_to(Cia402State::SwitchOnDisabled, now);
            }
            return;
        }

        // CiA 402 power state machine.
        match self.state {
            Cia402State::NotReadyToSwitchOn => {
                self.transition_to(Cia402State::SwitchOnDisabled, now);
            }
            Cia402State::SwitchOnDisabled => {
                if cw & 0x06 == 0x06 {
                    self.transition_to(Cia402State::ReadyToSwitchOn, now);
                }
            }
            Cia402State::ReadyToSwitchOn => {
                if cw & 0x02 == 0 {
                    self.transition_to(Cia402State::SwitchOnDisabled, now);
                } else if cw & 0x07 == 0x07 {
                    self.transition_to(Cia402State::SwitchedOn, now);
                }
            }
            Cia402State::SwitchedOn => {
                if cw & 0x02 == 0 {
                    self.transition_to(Cia402State::SwitchOnDisabled, now);
                } else if cw & 0x06 == 0x06 && cw & 0x01 == 0 {
                    self.transition_to(Cia402State::ReadyToSwitchOn, now);
                } else if cw & 0x0F == 0x0F {
                    self.transition_to(Cia402State::OperationEnabled, now);
                }
            }
            Cia402State::OperationEnabled => {
                if cw & 0x02 == 0 {
                    self.transition_to(Cia402State::SwitchOnDisabled, now);
                } else if cw & 0x04 == 0 {
                    self.transition_to(Cia402State::QuickStopActive, now);
                } else if cw & 0x08 == 0 && cw & 0x07 == 0x07 {
                    self.transition_to(Cia402State::SwitchedOn, now);
                }
            }
            Cia402State::QuickStopActive => {
                if cw & 0x02 == 0 {
                    self.transition_to(Cia402State::SwitchOnDisabled, now);
                } else if cw & 0x0F == 0x0F {
                    self.transition_to(Cia402State::OperationEnabled, now);
                }
            }
            Cia402State::Fault | Cia402State::FaultReactionActive => {}
        }

        if self.state == Cia402State::OperationEnabled {
            match self.active_mode {
                1 => {
                    let bit4 = cw & (1 << 4) != 0;
                    let old_bit4 = old & (1 << 4) != 0;
                    if bit4 && !old_bit4 {
                        self.start_profile_position(now);
                    } else if !bit4 {
                        self.pp.ack = false;
                    }
                }
                6 => {
                    let bit4 = cw & (1 << 4) != 0;
                    let old_bit4 = old & (1 << 4) != 0;
                    if bit4 && !old_bit4 {
                        self.start_homing(now);
                    } else if !bit4 && self.homing.active {
                        self.homing.active = false;
                        self.homing.started_at = None;
                    }
                }
                _ => {}
            }
        }
    }

    fn transition_to(&mut self, new_state: Cia402State, _now: Duration) {
        if self.state == new_state {
            return;
        }
        let old_state = self.state;
        self.state = new_state;

        if old_state == Cia402State::OperationEnabled && new_state != Cia402State::OperationEnabled
        {
            self.velocity = 0;
            self.pp.active = false;
            self.pp.ack = false;
            self.homing.active = false;
            self.homing.started_at = None;
            self.torque_actual = 0;
            self.torque = TorqueState::default();
        }
        if new_state == Cia402State::OperationEnabled {
            // Torque mode immediately tracks its target on the next advance.
        }
        self.refresh_dynamic_od();
    }

    fn start_profile_position(&mut self, _now: Duration) {
        let cw = self.od.u16(0x6040, 0);
        let commanded = self.od.i32(0x607A, 0);
        let relative = cw & (1 << 6) != 0;
        let target = if relative {
            let positioning_option = self.od.u16(0x60F2, 0);
            let base = if positioning_option == 1 {
                self.position
            } else {
                self.pp.last_target
            };
            base.saturating_add(commanded)
        } else {
            commanded
        };

        self.pp.target = target;
        self.pp.last_target = target;
        self.pp.ack = true;
        if target == self.position {
            self.pp.active = false;
            self.pp.reached = true;
            self.velocity = 0;
        } else {
            self.pp.active = true;
            self.pp.reached = false;
        }
        // Update the demand value for diagnostics.
        self.od.set_i32(0x6062, 0, target);
    }

    fn start_homing(&mut self, now: Duration) {
        self.homing.active = true;
        self.homing.started_at = Some(now);
        self.homing.at_home = false;
        self.homing.completed = false;
        self.homing.error = false;
        self.velocity = 0;
    }

    fn advance_motion(&mut self, dt: f64, now: Duration) {
        if self.state != Cia402State::OperationEnabled {
            self.velocity = 0;
            if self.state != Cia402State::OperationEnabled {
                self.torque_actual = 0;
                self.torque.reached = false;
            }
            return;
        }

        let halt = self.od.u16(0x6040, 0) & (1 << 8) != 0;
        match self.active_mode {
            1 => {
                self.update_torque_for_mode(0);
                if self.pp.active {
                    if halt {
                        self.velocity = 0;
                    } else {
                        let speed_units = self.od.u32(0x6081, 0) as f64;
                        let counts_per_s =
                            speed_units.max(1.0) * self.config.velocity_scale.max(1) as f64;
                        let remaining = self.pp.target as f64 - self.position as f64;
                        let step = counts_per_s * dt.max(0.0);
                        if remaining.abs() <= step || step == 0.0 && remaining.abs() <= f64::EPSILON
                        {
                            self.position = self.pp.target;
                            self.velocity = 0;
                            self.pp.active = false;
                            self.pp.reached = true;
                        } else {
                            let direction = remaining.signum();
                            self.position = (self.position as f64 + direction * step)
                                .round()
                                .clamp(i32::MIN as f64, i32::MAX as f64)
                                as i32;
                            self.velocity = (direction * counts_per_s)
                                .round()
                                .clamp(i32::MIN as f64, i32::MAX as f64)
                                as i32;
                            self.pp.reached = false;
                        }
                    }
                } else {
                    self.velocity = 0;
                }
            }
            2 | 3 => {
                self.update_torque_for_mode(0);
                let desired = if halt {
                    0.0
                } else {
                    self.pv_target as f64 * self.config.velocity_scale as f64
                };
                self.velocity = desired.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
                let delta = (self.velocity as f64 * dt.max(0.0)).round() as i64;
                self.position =
                    (self.position as i64 + delta).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                self.pv_reached = (self.velocity as f64 - desired).abs() <= 1.0;
            }
            4 => {
                self.update_torque_for_mode(1);
                self.velocity = 0;
            }
            6 => {
                self.update_torque_for_mode(0);
                if self.homing.active {
                    self.velocity = 0;
                    if let Some(started) = self.homing.started_at
                        && now.saturating_sub(started) >= self.config.homing_duration
                    {
                        self.homing.active = false;
                        self.homing.started_at = None;
                        self.homing.at_home = true;
                        self.homing.completed = true;
                        self.homing.error = false;
                        let offset = self.od.i32(0x607C, 0);
                        self.position = offset;
                        self.velocity = 0;
                    }
                } else {
                    self.velocity = 0;
                }
            }
            8 => {
                self.update_torque_for_mode(0);
                self.position = self.od.i32(0x607A, 0);
                self.velocity = 0;
            }
            9 => {
                self.update_torque_for_mode(0);
                let desired = if halt {
                    0.0
                } else {
                    self.pv_target as f64 * self.config.velocity_scale as f64
                };
                self.velocity = desired.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
                let delta = (self.velocity as f64 * dt.max(0.0)).round() as i64;
                self.position =
                    (self.position as i64 + delta).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                self.pv_reached = true;
            }
            10 => {
                self.update_torque_for_mode(1);
                self.velocity = 0;
            }
            _ => {
                self.velocity = 0;
                self.torque_actual = 0;
                self.torque = TorqueState::default();
                self.pv_reached = false;
            }
        }
    }

    fn update_torque_for_mode(&mut self, active_mode: u8) {
        if active_mode == 0 {
            self.torque_actual = 0;
            self.torque.reached = false;
            self.torque.limit_exceeded = false;
            return;
        }

        let cw = self.od.u16(0x6040, 0);
        let halt = cw & (1 << 8) != 0;
        let target = self.od.i16(0x6071, 0);
        let max_torque = self.od.u16(0x6072, 0) as i32;
        let max_current = self.od.u16(0x6073, 0) as i32;
        let limit = max_torque.min(max_current).max(0);
        let requested = target as i32;
        self.torque.limit_exceeded = requested.unsigned_abs() > limit as u32;
        let limited = requested.clamp(-limit, limit);
        self.torque_actual = if halt { 0 } else { limited as i16 };
        self.torque.reached = !halt && !self.torque.limit_exceeded;
    }

    fn compute_statusword(&self) -> u16 {
        let mut sw = self.state.status_bits() | STATUS_REMOTE;

        if self.state == Cia402State::OperationEnabled {
            match self.active_mode {
                1 => {
                    if self.pp.reached {
                        sw |= 1 << 10;
                    }
                    if self.pp.ack {
                        sw |= 1 << 12;
                    }
                }
                2 | 3 => {
                    if self.pv_reached {
                        sw |= 1 << 10;
                    }
                    if self.velocity == 0 {
                        sw |= 1 << 12;
                    }
                }
                4 => {
                    if self.torque.reached {
                        sw |= 1 << 10;
                    }
                    if self.torque.limit_exceeded {
                        sw |= 1 << 11;
                    }
                    if self.od.u16(0x6040, 0) & (1 << 8) != 0 {
                        sw |= 1 << 8; // axis braked / halt
                    }
                }
                6 => {
                    if self.homing.at_home {
                        sw |= 1 << 10;
                    }
                    if self.homing.completed {
                        sw |= 1 << 12;
                    }
                    if self.homing.error {
                        sw |= 1 << 13;
                    }
                }
                8..=10 => {
                    sw |= 1 << 10; // target reached
                    sw |= 1 << 12; // following target
                }
                _ => {}
            }
        }
        sw
    }

    fn refresh_dynamic_od(&mut self) {
        let sw = self.compute_statusword();
        self.od.set_u16(0x6041, 0, sw);
        self.od.set_i32(0x6064, 0, self.position);
        self.od.set_i32(0x6063, 0, self.position);
        if self.active_mode != 1 || !self.pp.active {
            self.od.set_i32(0x6062, 0, self.position);
        }
        self.od.set_i32(0x606C, 0, self.velocity);
        self.od.set_i32(0x606B, 0, self.velocity);
        let vl = self.velocity.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        self.od.set_i16(0x6043, 0, vl);
        self.od.set_i16(0x6044, 0, vl);
        self.od.set_i16(0x6077, 0, self.torque_actual);
        self.od.set_i16(0x6074, 0, self.torque_actual);
        self.od.set_i8(0x6061, 0, self.active_mode);
    }

    fn process_async_tpdos(&mut self, now: Duration) {
        if self.nmt_state != NmtState::Operational {
            return;
        }

        for i in 0..8 {
            let comm = self.tpdo.comms[i];
            if !comm.is_valid()
                || self.tpdo.maps[i].count == 0
                || !comm.is_async()
                || comm.is_rtr_only()
            {
                continue;
            }

            let Some(payload) = self.encode_tpdo(i) else {
                continue;
            };

            let inhibit = Duration::from_micros(comm.inhibit_time as u64 * 100);
            let event_timer = Duration::from_millis(comm.event_timer as u64);
            let runtime = &self.tpdo_runtime[i];

            let changed = runtime.last_payload.as_deref() != Some(payload.as_slice());
            let inhibit_ok = runtime
                .last_sent
                .is_none_or(|last| now.saturating_sub(last) >= inhibit);
            let periodic_due = comm.event_timer > 0
                && runtime
                    .last_sent
                    .is_none_or(|last| now.saturating_sub(last) >= inhibit.max(event_timer));

            if inhibit_ok && (changed || periodic_due) {
                self.send_tpdo(i, now);
            }
        }
    }

    fn send_tpdo(&mut self, i: usize, now: Duration) {
        let Some(payload) = self.encode_tpdo(i) else {
            return;
        };
        let comm = self.tpdo.comms[i];
        if !comm.is_valid() || self.tpdo.maps[i].count == 0 {
            return;
        }
        let msg = CanMessage::data(comm.can_id(), &payload);
        self.outbox.push(msg);
        self.tpdo_runtime[i].last_payload = Some(payload);
        self.tpdo_runtime[i].last_sent = Some(now);
    }

    fn encode_tpdo(&self, i: usize) -> Option<Vec<u8>> {
        let map = &self.tpdo.maps[i];
        if map.count == 0 {
            return None;
        }
        let total_bytes = map.total_bytes();
        if total_bytes == 0 {
            return None;
        }
        let mut out = vec![0u8; total_bytes];
        let mut bit_offset = 0usize;

        for entry in map.entries.iter().take(map.count as usize).take(8) {
            let index = ((entry >> 16) & 0xFFFF) as u16;
            let sub = ((entry >> 8) & 0xFF) as u8;
            let bits = (entry & 0xFF) as usize;
            let raw = if (0x0002..=0x0007).contains(&index) {
                0
            } else {
                self.od.get(index, sub).map(OdEntry::raw_u64).unwrap_or(0)
            };
            write_bits(&mut out, bit_offset, bits, raw);
            bit_offset += bits;
        }
        Some(out)
    }
}

fn valid_operation_mode(mode: i8) -> bool {
    matches!(
        mode,
        -2..=4 | 6..=10
    )
}

fn bytes_to_u64(bytes: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    let n = bytes.len().min(8);
    buf[..n].copy_from_slice(&bytes[..n]);
    u64::from_le_bytes(buf)
}

fn read_bits(data: &[u8; 8], bit_offset: usize, bit_len: usize) -> u64 {
    let mut out = 0u64;
    for i in 0..bit_len.min(64) {
        let bit = bit_offset + i;
        let byte_idx = bit / 8;
        if byte_idx >= 8 {
            break;
        }
        let value = (data[byte_idx] >> (bit % 8)) & 1;
        out |= (value as u64) << i;
    }
    out
}

fn write_bits(data: &mut [u8], bit_offset: usize, bit_len: usize, raw: u64) {
    for i in 0..bit_len.min(64) {
        let bit = bit_offset + i;
        let byte_idx = bit / 8;
        if byte_idx >= data.len() {
            break;
        }
        let mask = 1u8 << (bit % 8);
        if (raw >> i) & 1 != 0 {
            data[byte_idx] |= mask;
        } else {
            data[byte_idx] &= !mask;
        }
    }
}

// Keep the NMT error COB-ID constant visible for tooling/diagnostics even
// though the minimal drive model does not synthesize bus-off/error frames.
pub const EMCY_COB_ID_BASE: u16 = NMT_ERROR_BASE;

use std::time::Duration;

use nanotec_pd4_sim::{CanMessage, DEVICE_NAME_DEFAULT, Pd4Config, Pd4Drive};

struct Harness {
    drive: Pd4Drive,
    now: Duration,
    node: u8,
}

impl Harness {
    fn new(config: Pd4Config) -> Self {
        let node = config.node_id;
        Self {
            drive: Pd4Drive::new(config),
            now: Duration::ZERO,
            node,
        }
    }

    fn default_drive() -> Self {
        Self::new(Pd4Config::default())
    }

    fn tick(&mut self, ms: u64) -> Vec<CanMessage> {
        self.now += Duration::from_millis(ms);
        self.drive.tick(self.now)
    }

    fn send(&mut self, msg: CanMessage) -> Vec<CanMessage> {
        let out = self.drive.process_frame(&msg, self.now);
        self.now += Duration::from_millis(1);
        out
    }

    fn send_raw(&mut self, id: u16, data: &[u8]) -> Vec<CanMessage> {
        self.send(CanMessage::data(id, data))
    }

    /// Process a frame at the current timestamp without advancing wall time.
    fn send_now(&mut self, msg: CanMessage) -> Vec<CanMessage> {
        self.drive.process_frame(&msg, self.now)
    }

    fn send_raw_now(&mut self, id: u16, data: &[u8]) -> Vec<CanMessage> {
        self.send_now(CanMessage::data(id, data))
    }

    fn filter(frames: &[CanMessage], id: u16) -> Vec<CanMessage> {
        frames.iter().filter(|f| f.id == id).copied().collect()
    }

    fn sdo_request_raw(&mut self, index: u16, sub: u8, cmd: u8, data: &[u8]) -> CanMessage {
        let mut payload = [0u8; 8];
        payload[0] = cmd;
        payload[1..3].copy_from_slice(&index.to_le_bytes());
        payload[3] = sub;
        payload[4..4 + data.len()].copy_from_slice(data);
        let response_id = 0x580 + self.node as u16;
        let out = self.send_raw(0x600 + self.node as u16, &payload);
        *Self::filter(&out, response_id)
            .first()
            .expect("SDO response expected")
    }

    fn sdo_upload(&mut self, index: u16, sub: u8) -> Result<Vec<u8>, u32> {
        let response = self.sdo_request_raw(index, sub, 0x40, &[]);
        let data = response.payload();
        if data[0] == 0x80 {
            return Err(u32::from_le_bytes(data[4..8].try_into().unwrap()));
        }
        let expedited = match data[0] {
            0x4F => Some(1usize),
            0x4B => Some(2usize),
            0x47 => Some(3usize),
            0x43 => Some(4usize),
            _ => None,
        };
        if let Some(len) = expedited {
            return Ok(data[4..4 + len].to_vec());
        }
        assert_eq!(data[0], 0x41, "expected segmented upload response");
        let size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        let mut out = Vec::with_capacity(size);
        let mut toggle = false;
        loop {
            let cmd = 0x60 | if toggle { 0x10 } else { 0 };
            let response = self.sdo_request_raw(index, sub, cmd, &[]);
            let data = response.payload();
            if data[0] == 0x80 {
                return Err(u32::from_le_bytes(data[4..8].try_into().unwrap()));
            }
            toggle = !toggle;
            let unused = ((data[0] >> 1) & 0x07) as usize;
            let last = data[0] & 0x01 != 0;
            let chunk_len = 7 - unused;
            out.extend_from_slice(&data[1..1 + chunk_len]);
            if last {
                break;
            }
        }
        assert_eq!(out.len(), size, "segmented upload length mismatch");
        Ok(out)
    }

    fn sdo_download(&mut self, index: u16, sub: u8, bytes: &[u8]) -> Result<(), u32> {
        let response_id = 0x580 + self.node as u16;
        let response = if bytes.len() <= 4 {
            let cmd = match bytes.len() {
                1 => 0x2F,
                2 => 0x2B,
                3 => 0x27,
                4 => 0x23,
                _ => unreachable!(),
            };
            self.sdo_request_raw(index, sub, cmd, bytes)
        } else {
            let init = self.sdo_request_raw(index, sub, 0x21, &(bytes.len() as u32).to_le_bytes());
            let data = init.payload();
            if data[0] == 0x80 {
                return Err(u32::from_le_bytes(data[4..8].try_into().unwrap()));
            }
            let mut toggle = false;
            let mut last_response = init;
            for chunk in bytes.chunks(7) {
                let mut payload = [0u8; 7];
                payload[..chunk.len()].copy_from_slice(chunk);
                let cmd = if toggle { 0x10 } else { 0x00 } | (((7 - chunk.len()) as u8) << 1);
                let mut request = [0u8; 8];
                request[0] = cmd;
                request[1..1 + chunk.len()].copy_from_slice(chunk);
                let out = self.send_raw(0x600 + self.node as u16, &request);
                last_response = *Self::filter(&out, response_id)
                    .first()
                    .expect("segment download response");
                toggle = !toggle;
            }
            last_response
        };
        let data = response.payload();
        if data[0] == 0x80 {
            Err(u32::from_le_bytes(data[4..8].try_into().unwrap()))
        } else {
            Ok(())
        }
    }

    fn sdo_upload_u32(&mut self, index: u16, sub: u8) -> u32 {
        let bytes = self.sdo_upload(index, sub).unwrap();
        let mut buf = [0u8; 4];
        buf[..bytes.len()].copy_from_slice(&bytes);
        u32::from_le_bytes(buf)
    }

    fn nmt(&mut self, cmd: u8, node: u8) -> Vec<CanMessage> {
        self.send_raw(0x000, &[cmd, node])
    }

    fn start_operational(&mut self) -> Vec<CanMessage> {
        self.nmt(0x01, self.node)
    }
}

#[test]
fn bootup_nmt_state_frames_heartbeat_and_node_guarding() {
    let mut h = Harness::default_drive();
    assert_eq!(
        h.drive.nmt_state(),
        nanotec_pd4_sim::NmtState::PreOperational
    );

    let boot = h.tick(0);
    let heartbeat = Harness::filter(&boot, 0x701);
    assert_eq!(heartbeat.len(), 1);
    assert_eq!(heartbeat[0].payload(), &[0x00]);

    let out = h.nmt(0x01, 1);
    let state = Harness::filter(&out, 0x701);
    assert!(state.iter().any(|f| f.payload() == [0x05]));
    assert_eq!(h.drive.nmt_state(), nanotec_pd4_sim::NmtState::Operational);

    // Commands addressed to another node are ignored.
    let out = h.nmt(0x80, 2);
    assert!(Harness::filter(&out, 0x701).is_empty());
    assert_eq!(h.drive.nmt_state(), nanotec_pd4_sim::NmtState::Operational);

    // Broadcast commands affect the drive.
    let out = h.nmt(0x80, 0);
    assert!(
        Harness::filter(&out, 0x701)
            .iter()
            .any(|f| f.payload() == [0x7F])
    );
    assert_eq!(
        h.drive.nmt_state(),
        nanotec_pd4_sim::NmtState::PreOperational
    );

    // Producer heartbeat (0x1017) in milliseconds.
    h.sdo_download(0x1017, 0, &20u16.to_le_bytes()).unwrap();
    assert!(Harness::filter(&h.tick(10), 0x701).is_empty());
    let ticked = h.tick(10);
    let hb = Harness::filter(&ticked, 0x701);
    assert_eq!(hb.len(), 1);
    assert_eq!(hb[0].payload(), &[0x7F]);
    let ticked = h.tick(20);
    let hb = Harness::filter(&ticked, 0x701);
    assert_eq!(hb.len(), 1);

    // With producer heartbeat off, an RTR node-guarding request is answered
    // with a toggling state byte.
    h.sdo_download(0x1017, 0, &0u16.to_le_bytes()).unwrap();
    let out = h.send(CanMessage::remote(0x701, 0));
    let guard1 = Harness::filter(&out, 0x701);
    assert_eq!(guard1.len(), 1);
    assert_eq!(guard1[0].payload()[0] & 0x7F, 0x7F);
    let toggle1 = guard1[0].payload()[0] & 0x80;
    let out = h.send(CanMessage::remote(0x701, 0));
    let guard2 = Harness::filter(&out, 0x701);
    assert_eq!(guard2.len(), 1);
    assert_eq!(guard2[0].payload()[0] & 0x7F, 0x7F);
    assert_ne!(guard2[0].payload()[0] & 0x80, toggle1);
}

#[test]
fn sdo_expedited_segmented_identity_and_abort_codes() {
    let mut h = Harness::default_drive();

    // Identity / object dictionary values from the PD4-C manual.
    assert_eq!(h.sdo_upload_u32(0x1000, 0), 0x0004_0192);
    assert_eq!(h.sdo_upload_u32(0x1018, 1), 0x0000_026C);
    assert_eq!(h.sdo_upload_u32(0x1018, 2), 0x0000_00BB);
    assert_eq!(h.sdo_upload_u32(0x6502, 0), 0x0000_03EF);
    assert_eq!(
        h.sdo_upload(0x1008, 0).unwrap(),
        DEVICE_NAME_DEFAULT.as_bytes()
    );
    assert_eq!(h.sdo_upload_u32(0x1018, 0), 4);

    // Expedited round-trip.
    h.sdo_download(0x607A, 0, &123456i32.to_le_bytes()).unwrap();
    assert_eq!(h.sdo_upload(0x607A, 0).unwrap(), 123456i32.to_le_bytes());

    // A 4-byte write to a 16-bit object is accepted and truncated the way
    // some older test parametrisations in this workspace rely on.
    h.sdo_download(0x1017, 0, &1000i32.to_le_bytes()).unwrap();
    assert_eq!(h.sdo_upload(0x1017, 0).unwrap(), 1000u16.to_le_bytes());

    // Standard SDO abort codes.
    assert_eq!(
        h.sdo_upload(0x9999, 0),
        Err(0x0602_0000),
        "nonexistent object"
    );
    assert_eq!(
        h.sdo_upload(0x1000, 1),
        Err(0x0609_0011),
        "nonexistent subindex"
    );
    assert_eq!(
        h.sdo_download(0x1000, 0, &[0; 4]),
        Err(0x0601_0002),
        "read-only object"
    );
    assert_eq!(
        h.sdo_download(0x6060, 0, &[99]),
        Err(0x0609_0031),
        "unsupported operation mode"
    );

    // Client abort cancels an in-flight segmented upload and is unconfirmed.
    let response = h.sdo_request_raw(0x1008, 0, 0x40, &[]);
    assert_eq!(response.payload()[0], 0x41);
    let mut abort_frame = [0u8; 8];
    abort_frame[0] = 0x80;
    abort_frame[1..3].copy_from_slice(&0x1008u16.to_le_bytes());
    abort_frame[4..8].copy_from_slice(&0x0504_0001u32.to_le_bytes());
    let out = h.send_raw(0x600 + h.node as u16, &abort_frame);
    assert!(Harness::filter(&out, 0x580 + h.node as u16).is_empty());
    let out = h.send_raw(0x600 + h.node as u16, &[0x60, 0, 0, 0, 0, 0, 0, 0]);
    let response = Harness::filter(&out, 0x580 + h.node as u16);
    assert_eq!(response.len(), 1);
    assert_eq!(response[0].payload()[0], 0x80);
}

#[test]
fn pdo_default_mapping_and_remapping_validation() {
    let mut h = Harness::default_drive();

    // Preset PDO mappings from the PD4 manual.
    assert_eq!(h.sdo_upload_u32(0x1400, 1), 0x201);
    assert_eq!(h.sdo_upload_u32(0x1401, 1), 0x301);
    assert_eq!(h.sdo_upload_u32(0x1800, 1), 0x181);
    assert_eq!(h.sdo_upload_u32(0x1600, 1), 0x6040_0010);
    assert_eq!(h.sdo_upload_u32(0x1600, 2), 0x6060_0008);
    assert_eq!(h.sdo_upload_u32(0x1A00, 1), 0x6041_0010);
    assert_eq!(h.sdo_upload_u32(0x1A00, 2), 0x6061_0008);
    assert_eq!(h.sdo_upload(0x1600, 0).unwrap(), [2]);
    assert_eq!(h.sdo_upload(0x1800, 0).unwrap(), [6]);

    // Invalid mappings are rejected: read-only object in RPDO, and >64 bits.
    h.sdo_download(0x1600, 0, &[0]).unwrap();
    assert_eq!(
        h.sdo_download(0x1600, 1, &0x1000_0010u32.to_le_bytes()),
        Err(0x0604_0041)
    );
    assert_eq!(
        h.sdo_download(0x1600, 1, &0x607A_0020u32.to_le_bytes()),
        Ok(())
    );
    assert_eq!(
        h.sdo_download(0x1600, 2, &0x6081_0020u32.to_le_bytes()),
        Ok(())
    );
    assert_eq!(
        h.sdo_download(0x1600, 3, &0x607C_0020u32.to_le_bytes()),
        Ok(())
    );
    assert_eq!(
        h.sdo_download(0x1600, 0, &[3]),
        Err(0x0604_0042),
        "3 x 32-bit mapping exceeds 8 bytes"
    );
    // Restore a valid two-entry mapping.
    assert_eq!(h.sdo_download(0x1600, 0, &[2]), Ok(()));

    // PDO configuration is only allowed outside Operational.
    h.start_operational();
    assert_eq!(h.sdo_download(0x1600, 0, &[1]), Err(0x0800_0022));
}

#[test]
fn default_rpdo_and_tpdo_exchange_with_sync_and_onchange() {
    let mut h = Harness::default_drive();

    // Make TPDO1 and TPDO2 synchronous (every SYNC) and keep RPDO async.
    h.sdo_download(0x1800, 2, &[1]).unwrap();
    h.sdo_download(0x1801, 2, &[1]).unwrap();
    h.start_operational();

    // Enable the CiA 402 state machine via RPDO1:
    // bytes = controlword (u16) + mode of operation (i8).
    let rpdo1 = 0x200 + h.node as u16;
    let send_cw = |h: &mut Harness, cw: u16, mode: u8| {
        let out = h.send_raw(rpdo1, &[cw as u8, (cw >> 8) as u8, mode]);
        let _ = out;
    };

    send_cw(&mut h, 0x06, 1); // Shutdown -> ReadyToSwitchOn
    assert_eq!(
        h.drive.cia402_state(),
        nanotec_pd4_sim::Cia402State::ReadyToSwitchOn
    );
    send_cw(&mut h, 0x07, 1); // Switch on
    assert_eq!(
        h.drive.cia402_state(),
        nanotec_pd4_sim::Cia402State::SwitchedOn
    );
    send_cw(&mut h, 0x0F, 1); // Enable operation
    assert_eq!(
        h.drive.cia402_state(),
        nanotec_pd4_sim::Cia402State::OperationEnabled
    );

    // SYNC samples the drive status and emits TPDO1 (statusword + opmode).
    let out = h.send_raw(0x080, &[]);
    let tpdo1 = Harness::filter(&out, 0x180 + h.node as u16);
    assert_eq!(tpdo1.len(), 1);
    let payload = tpdo1[0].payload();
    assert_eq!(payload.len(), 3);
    let sw = u16::from_le_bytes([payload[0], payload[1]]);
    assert_eq!(sw & 0x6F, 0x27, "statusword OperationEnabled bits");
    assert_eq!(payload[2], 1);

    // TPDO2 preset is position actual value (4 bytes).
    let tpdo2 = Harness::filter(&out, 0x280 + h.node as u16);
    assert_eq!(tpdo2.len(), 1);
    assert_eq!(tpdo2[0].payload().len(), 4);

    // RPDO2 preset maps target position + profile velocity.
    let rpdo2 = 0x300 + h.node as u16;
    let mut payload = [0u8; 8];
    payload[..4].copy_from_slice(&321i32.to_le_bytes());
    payload[4..].copy_from_slice(&10u32.to_le_bytes());
    let _ = h.send_raw(rpdo2, &payload);
    assert_eq!(h.sdo_upload_u32(0x607A, 0) as i32, 321);
    assert_eq!(h.sdo_upload_u32(0x6081, 0), 10);

    // RPDO4 preset maps digital outputs 0x60FE:01 (32 bits).
    let rpdo4 = 0x500 + h.node as u16;
    let _ = h.send_raw(rpdo4, &0x0000_0005u32.to_le_bytes());
    assert_eq!(h.sdo_upload_u32(0x60FE, 1), 5);
}

#[test]
fn profile_position_handshake_absolute_and_relative_motion() {
    let mut h = Harness::default_drive();
    let rpdo1 = 0x200 + h.node as u16;
    let rpdo2 = 0x300 + h.node as u16;
    h.start_operational();

    // Enable in Profile Position mode.
    for cw in [0x06u16, 0x07, 0x0F] {
        let _ = h.send_raw(rpdo1, &[cw as u8, (cw >> 8) as u8, 1]);
    }
    assert_eq!(
        h.drive.cia402_state(),
        nanotec_pd4_sim::Cia402State::OperationEnabled
    );

    // Absolute move: target=100, profile velocity=10.
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&100i32.to_le_bytes());
    p[4..].copy_from_slice(&10u32.to_le_bytes());
    let _ = h.send_raw(rpdo2, &p);

    // Controlword bit 4 rising edge starts the move and sets set-point ack.
    let _ = h.send_raw(rpdo1, &[0x1F, 0x00, 1]);
    let sw = h.drive.statusword();
    assert_ne!(sw & (1 << 12), 0, "setpoint acknowledge");
    assert_eq!(sw & (1 << 10), 0, "not yet at target");

    // Clear bit 4 (handshake completes), then wait for motion.
    let _ = h.send_raw(rpdo1, &[0x0F, 0x00, 1]);
    assert_eq!(h.drive.statusword() & (1 << 12), 0);
    let _ = h.tick(200);
    assert_eq!(h.drive.position(), 100);
    assert_ne!(h.drive.statusword() & (1 << 10), 0, "target reached");

    // Relative move backwards by 100 counts (relative to preceding target).
    p[..4].copy_from_slice(&(-100i32).to_le_bytes());
    let _ = h.send_raw(rpdo2, &p);
    let _ = h.send_raw(rpdo1, &[0x5F, 0x00, 1]); // bit4 | relative(bit6)
    assert_ne!(h.drive.statusword() & (1 << 12), 0);
    let _ = h.send_raw(rpdo1, &[0x4F, 0x00, 1]); // clear bit4, keep relative
    let _ = h.tick(200);
    assert_eq!(h.drive.position(), 0);
    assert_ne!(h.drive.statusword() & (1 << 10), 0);

    // A subsequent absolute move to -50 with a fresh rising edge.
    p[..4].copy_from_slice(&(-50i32).to_le_bytes());
    let _ = h.send_raw(rpdo2, &p);
    let _ = h.send_raw(rpdo1, &[0x1F, 0x00, 1]);
    let _ = h.tick(200);
    assert_eq!(h.drive.position(), -50);
}

#[test]
fn homing_torque_and_cyclic_synchronous_position() {
    let mut h = Harness::default_drive();
    let rpdo1 = 0x200 + h.node as u16;
    h.start_operational();

    // Enable in Homing mode (6).
    for cw in [0x06u16, 0x07, 0x0F] {
        let _ = h.send_raw(rpdo1, &[cw as u8, (cw >> 8) as u8, 6]);
    }
    let _ = h.send_raw(rpdo1, &[0x1F, 0x00, 6]); // bit 4 starts homing
    let sw = h.drive.statusword();
    assert_eq!(sw & (1 << 12), 0, "homing not complete yet");
    let _ = h.tick(30);
    let sw = h.drive.statusword();
    assert_ne!(sw & (1 << 10), 0, "at home");
    assert_ne!(sw & (1 << 12), 0, "homing completed");
    assert_eq!(sw & (1 << 13), 0, "no homing error");
    assert_eq!(h.drive.position(), 0);

    // Switch to Profile Torque (4), target 69. Torque ramps instead of
    // jumping to the target in one step.
    let _ = h.send_raw(rpdo1, &[0x0F, 0x00, 4]);
    h.sdo_download(0x6071, 0, &69i16.to_le_bytes()).unwrap();
    let _ = h.tick(1);
    let ramping = h.drive.torque_actual();
    assert!(
        ramping > 0 && ramping < 69,
        "torque should ramp, got {ramping}"
    );
    assert_eq!(h.drive.statusword() & (1 << 10), 0, "not reached yet");
    let _ = h.tick(50);
    let sw = h.drive.statusword();
    assert_ne!(sw & (1 << 10), 0, "torque reached");
    assert_eq!(sw & (1 << 11), 0, "no torque limit");
    assert_eq!(sw & (1 << 8), 0, "not braked");
    assert_eq!(h.drive.torque_actual(), 69);

    // Negative target also ramps continuously.
    h.sdo_download(0x6071, 0, &(-69i16).to_le_bytes()).unwrap();
    let _ = h.tick(1);
    let transitioning = h.drive.torque_actual();
    assert!(
        transitioning < ramping && transitioning > -69,
        "torque should ramp toward negative target, got {transitioning}"
    );
    let _ = h.tick(50);
    assert_eq!(h.drive.torque_actual(), -69);
    assert_ne!(h.drive.statusword() & (1 << 10), 0);

    // Limit exceeded reports bit 11 and clamps actual torque to max torque
    // after the ramp settles.
    h.sdo_download(0x6072, 0, &200u16.to_le_bytes()).unwrap();
    h.sdo_download(0x6071, 0, &300i16.to_le_bytes()).unwrap();
    let _ = h.tick(1);
    assert_ne!(h.drive.statusword() & (1 << 11), 0);
    assert!(h.drive.torque_actual() < 200);
    let _ = h.tick(100);
    assert_eq!(h.drive.torque_actual(), 200);

    // Cyclic Synchronous Position (8) follows target position from RPDO2
    // through accelerating velocity instead of snapping to the target.
    let _ = h.send_raw(rpdo1, &[0x0F, 0x00, 8]);
    let rpdo2 = 0x300 + h.node as u16;
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&1234i32.to_le_bytes());
    p[4..].copy_from_slice(&500u32.to_le_bytes());
    let _ = h.send_raw(rpdo2, &p);
    let _ = h.tick(10);
    assert!(
        h.drive.position() > 0 && h.drive.position() < 1234,
        "position should move continuously, got {}",
        h.drive.position()
    );
    assert_eq!(h.drive.statusword() & (1 << 10), 0, "not reached yet");
    let _ = h.tick(500);
    assert_eq!(h.drive.position(), 1234);
    assert_eq!(h.drive.velocity(), 0);
    let sw = h.drive.statusword();
    assert_ne!(sw & (1 << 10), 0);
    assert_ne!(sw & (1 << 12), 0);
}

#[test]
fn async_tpdo_inhibit_event_timer_and_nmt_reset() {
    let mut h = Harness::default_drive();
    // TPDO1 on-change with 1 ms event timer and no inhibit time.
    h.sdo_download(0x1800, 5, &1u16.to_le_bytes()).unwrap();
    h.sdo_download(0x1800, 3, &0u16.to_le_bytes()).unwrap();
    h.start_operational();
    let tpdo1_id = 0x180 + h.node as u16;

    // First tick after entering Operational sends TPDO1.
    let out = h.tick(1);
    assert_eq!(Harness::filter(&out, tpdo1_id).len(), 1);

    // Event timer retransmits even without a value change.
    let out = h.tick(1);
    assert_eq!(Harness::filter(&out, tpdo1_id).len(), 1);
    let out = h.tick(1);
    assert_eq!(Harness::filter(&out, tpdo1_id).len(), 1);

    // Reset communication restores preset PDO configuration and emits bootup.
    let out = h.nmt(0x82, h.node);
    assert!(
        Harness::filter(&out, 0x700 + h.node as u16)
            .iter()
            .any(|f| f.payload() == [0x00])
    );
    assert_eq!(
        h.drive.nmt_state(),
        nanotec_pd4_sim::NmtState::PreOperational
    );
    assert_eq!(h.sdo_upload(0x1800, 2).unwrap(), [0xFF]);
    // Default TPDO1 mapping comes back.
    assert_eq!(h.sdo_upload_u32(0x1A00, 1), 0x6041_0010);
}

fn enable_mode(h: &mut Harness, mode: u8) {
    let rpdo1 = 0x200 + h.node as u16;
    h.start_operational();
    for cw in [0x06u16, 0x07, 0x0F] {
        let _ = h.send_raw(rpdo1, &[cw as u8, (cw >> 8) as u8, mode]);
    }
    assert_eq!(
        h.drive.cia402_state(),
        nanotec_pd4_sim::Cia402State::OperationEnabled
    );
}

#[test]
fn physics_torque_velocity_and_position_are_continuous() {
    let mut h = Harness::new(Pd4Config::default());
    let rpdo1 = 0x200 + h.node as u16;
    let rpdo2 = 0x300 + h.node as u16;
    let rpdo3 = 0x400 + h.node as u16;
    enable_mode(&mut h, 2); // Profile Velocity

    // Velocity ramps from zero instead of jumping.
    let _ = h.send_raw(rpdo3, &20i16.to_le_bytes());
    let _ = h.tick(10);
    let vel_early = h.drive.velocity();
    assert!(
        vel_early > 0 && vel_early < 20 * 60,
        "velocity should ramp, got {vel_early}"
    );
    assert_eq!(h.drive.statusword() & (1 << 10), 0, "not at speed yet");
    let pos_early = h.drive.position();
    assert!(pos_early > 0, "position should integrate velocity");
    let _ = h.tick(10);
    let pos_later = h.drive.position();
    assert!(
        pos_later > pos_early,
        "position should keep changing while moving"
    );
    let _ = h.tick(100);
    assert_eq!(h.drive.velocity(), 20 * 60);
    assert_ne!(h.drive.statusword() & (1 << 10), 0, "velocity reached");

    // Stopping also ramps velocity down and continues integrating position.
    let _ = h.send_raw(rpdo3, &0i16.to_le_bytes());
    let _ = h.tick(1);
    let vel_stopping = h.drive.velocity();
    assert!(
        vel_stopping > 0 && vel_stopping < 20 * 60,
        "velocity should decelerate, got {vel_stopping}"
    );
    let pos_before_stop = h.drive.position();
    let _ = h.tick(10);
    assert!(
        h.drive.position() > pos_before_stop,
        "position should continue during deceleration"
    );
    let _ = h.tick(100);
    assert_eq!(h.drive.velocity(), 0);

    // Profile Position accelerates, moves through intermediate positions and
    // only reports target reached after arriving.
    let _ = h.send_raw(rpdo1, &[0x0Fu8, 0x00, 1]);
    let start_pos = h.drive.position();
    let target = start_pos + 100;
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&target.to_le_bytes());
    p[4..].copy_from_slice(&10u32.to_le_bytes());
    let _ = h.send_raw(rpdo2, &p);
    let _ = h.send_raw(rpdo1, &[0x1Fu8, 0x00, 1]);
    let _ = h.tick(10);
    let pos_a = h.drive.position();
    assert!(
        pos_a > start_pos && pos_a < target,
        "position should be between start and target, got {pos_a} (start {start_pos}, target {target})"
    );
    assert_eq!(h.drive.statusword() & (1 << 10), 0, "not reached yet");
    let _ = h.tick(20);
    let pos_b = h.drive.position();
    assert!(
        pos_b > pos_a && pos_b < target,
        "position should advance continuously: {pos_a} -> {pos_b}"
    );
    let _ = h.tick(300);
    assert_eq!(h.drive.position(), target);
    assert_eq!(h.drive.velocity(), 0);
    assert_ne!(h.drive.statusword() & (1 << 10), 0);
}

fn moving_profile_position_drive(timebase: f64) -> Harness {
    let mut h = Harness::new(Pd4Config {
        physics_timebase: timebase,
        ..Pd4Config::default()
    });
    let rpdo1 = 0x200 + h.node as u16;
    let rpdo2 = 0x300 + h.node as u16;
    // Configure at simulation time zero so setup frames do not advance physics.
    let _ = h.send_raw_now(0x000, &[0x01, h.node]);
    for cw in [0x06u16, 0x07, 0x0F] {
        let _ = h.send_raw_now(rpdo1, &[cw as u8, (cw >> 8) as u8, 1]);
    }
    let mut p = [0u8; 8];
    p[..4].copy_from_slice(&1000i32.to_le_bytes());
    p[4..].copy_from_slice(&10u32.to_le_bytes());
    let _ = h.send_raw_now(rpdo2, &p);
    let _ = h.send_raw_now(rpdo1, &[0x1Fu8, 0x00, 1]);
    let _ = h.send_raw_now(rpdo1, &[0x0Fu8, 0x00, 1]);
    assert_eq!(
        h.drive.cia402_state(),
        nanotec_pd4_sim::Cia402State::OperationEnabled
    );
    h
}

#[test]
fn physics_timebase_scales_simulated_motion_and_homing() {
    // 100 ms wall time at 1.0x equals 50 ms wall time at 2.0x and 200 ms at 0.5x.
    let mut normal = moving_profile_position_drive(1.0);
    let mut fast = moving_profile_position_drive(2.0);
    let mut slow = moving_profile_position_drive(0.5);
    let _ = normal.tick(100);
    let _ = fast.tick(50);
    let _ = slow.tick(200);

    assert!(normal.drive.position() > 0);
    assert_eq!(fast.drive.position(), normal.drive.position());
    assert_eq!(fast.drive.velocity(), normal.drive.velocity());
    assert_eq!(slow.drive.position(), normal.drive.position());
    assert_eq!(slow.drive.velocity(), normal.drive.velocity());
    assert_eq!(fast.drive.physics_time(), normal.drive.physics_time());
    assert_eq!(slow.drive.physics_time(), normal.drive.physics_time());

    // At half the wall time the fast drive has not moved as far yet.
    let mut fast_short = moving_profile_position_drive(2.0);
    let _ = fast_short.tick(10);
    let mut normal_short = moving_profile_position_drive(1.0);
    let _ = normal_short.tick(10);
    assert!(
        fast_short.drive.position() > normal_short.drive.position(),
        "faster timebase should progress further in the same wall time"
    );

    // Homing duration is also measured in simulated physics time.
    fn homing_drive(timebase: f64) -> Harness {
        let mut h = Harness::new(Pd4Config {
            physics_timebase: timebase,
            ..Pd4Config::default()
        });
        let rpdo1 = 0x200 + h.node as u16;
        let _ = h.send_raw_now(0x000, &[0x01, h.node]);
        for cw in [0x06u16, 0x07, 0x0F] {
            let _ = h.send_raw_now(rpdo1, &[cw as u8, (cw >> 8) as u8, 6]);
        }
        let _ = h.send_raw_now(rpdo1, &[0x1Fu8, 0x00, 6]);
        h
    }
    let mut homing_normal = homing_drive(1.0);
    let mut homing_fast = homing_drive(2.0);
    let _ = homing_normal.tick(10);
    let _ = homing_fast.tick(5);
    // Both have 10 ms of simulated homing: below the configured 25 ms.
    assert_eq!(homing_normal.drive.statusword() & (1 << 12), 0);
    assert_eq!(homing_fast.drive.statusword() & (1 << 12), 0);
    let _ = homing_normal.tick(20);
    let _ = homing_fast.tick(10);
    assert_ne!(homing_normal.drive.statusword() & (1 << 12), 0);
    assert_ne!(homing_fast.drive.statusword() & (1 << 12), 0);
}

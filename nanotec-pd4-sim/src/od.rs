//! Object dictionary and PDO configuration for the PD4-C drive.

use std::collections::BTreeMap;

pub const DEVICE_NAME_DEFAULT: &str = "PD4-C6018L4204-E-08";
pub const DEVICE_TYPE_PD4_C6018: u32 = 0x0004_0192; // CiA 402, stepper motor
pub const SOFTWARE_VERSION: &str = "FIR-v2213-B1029645";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataType {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    VisibleString,
}

impl DataType {
    pub const fn size(self) -> Option<usize> {
        match self {
            DataType::U8 | DataType::I8 => Some(1),
            DataType::U16 | DataType::I16 => Some(2),
            DataType::U32 | DataType::I32 => Some(4),
            DataType::VisibleString => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    ReadWrite,
    WriteOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdoDir {
    None,
    Rpdo,
    Tpdo,
    Both,
}

impl PdoDir {
    pub const fn allows_rpdo(self) -> bool {
        matches!(self, PdoDir::Rpdo | PdoDir::Both)
    }

    pub const fn allows_tpdo(self) -> bool {
        matches!(self, PdoDir::Tpdo | PdoDir::Both)
    }
}

#[derive(Clone, Debug)]
pub struct OdEntry {
    pub name: &'static str,
    pub data_type: DataType,
    pub access: Access,
    pub pdo: PdoDir,
    /// Little-endian integer bytes, or raw bytes for VisibleString (no NUL).
    pub data: Vec<u8>,
}

impl OdEntry {
    fn integer(
        name: &'static str,
        data_type: DataType,
        access: Access,
        pdo: PdoDir,
        raw: u64,
    ) -> Self {
        let size = data_type.size().expect("integer data type");
        let mut data = vec![0u8; size];
        for (i, byte) in data.iter_mut().enumerate().take(size.min(8)) {
            *byte = (raw >> (8 * i)) as u8;
        }
        Self {
            name,
            data_type,
            access,
            pdo,
            data,
        }
    }

    pub fn u8(name: &'static str, access: Access, pdo: PdoDir, v: u8) -> Self {
        Self::integer(name, DataType::U8, access, pdo, v as u64)
    }

    pub fn i8(name: &'static str, access: Access, pdo: PdoDir, v: i8) -> Self {
        Self::integer(name, DataType::I8, access, pdo, v as u8 as u64)
    }

    pub fn u16(name: &'static str, access: Access, pdo: PdoDir, v: u16) -> Self {
        Self::integer(name, DataType::U16, access, pdo, v as u64)
    }

    pub fn i16(name: &'static str, access: Access, pdo: PdoDir, v: i16) -> Self {
        Self::integer(name, DataType::I16, access, pdo, v as u16 as u64)
    }

    pub fn u32(name: &'static str, access: Access, pdo: PdoDir, v: u32) -> Self {
        Self::integer(name, DataType::U32, access, pdo, v as u64)
    }

    pub fn i32(name: &'static str, access: Access, pdo: PdoDir, v: i32) -> Self {
        Self::integer(name, DataType::I32, access, pdo, v as u32 as u64)
    }

    pub fn string(name: &'static str, access: Access, pdo: PdoDir, v: &str) -> Self {
        Self {
            name,
            data_type: DataType::VisibleString,
            access,
            pdo,
            data: v.as_bytes().to_vec(),
        }
    }

    pub fn len_bytes(&self) -> usize {
        match self.data_type.size() {
            Some(size) => size,
            None => self.data.len(),
        }
    }

    pub fn raw_u64(&self) -> u64 {
        let mut bytes = [0u8; 8];
        let n = self.data.len().min(8);
        bytes[..n].copy_from_slice(&self.data[..n]);
        u64::from_le_bytes(bytes)
    }

    pub fn as_u8(&self) -> u8 {
        self.raw_u64() as u8
    }

    pub fn as_i8(&self) -> i8 {
        self.raw_u64() as u8 as i8
    }

    pub fn as_u16(&self) -> u16 {
        self.raw_u64() as u16
    }

    pub fn as_i16(&self) -> i16 {
        self.raw_u64() as u16 as i16
    }

    pub fn as_u32(&self) -> u32 {
        self.raw_u64() as u32
    }

    pub fn as_i32(&self) -> i32 {
        self.raw_u64() as u32 as i32
    }

    pub fn set_raw(&mut self, raw: u64) {
        if let Some(size) = self.data_type.size() {
            self.data.resize(size, 0);
            for (i, byte) in self.data.iter_mut().enumerate().take(size.min(8)) {
                *byte = (raw >> (8 * i)) as u8;
            }
        } else {
            self.data = (raw as u32).to_le_bytes().to_vec();
        }
    }

    pub fn set_bytes(&mut self, bytes: &[u8]) {
        if self.data_type == DataType::VisibleString {
            self.data = bytes.to_vec();
        } else {
            let mut raw = [0u8; 8];
            let n = bytes.len().min(8);
            raw[..n].copy_from_slice(&bytes[..n]);
            self.set_raw(u64::from_le_bytes(raw));
        }
    }
}

pub type OdKey = (u16, u8);

#[derive(Debug)]
pub struct ObjectDictionary {
    entries: BTreeMap<OdKey, OdEntry>,
}

impl ObjectDictionary {
    pub fn pd4_c6018(device_name: &str) -> Self {
        let mut od = Self {
            entries: BTreeMap::new(),
        };
        od.populate(device_name);
        od
    }

    pub fn reset(&mut self, device_name: &str) {
        self.entries.clear();
        self.populate(device_name);
    }

    pub fn get(&self, index: u16, sub: u8) -> Option<&OdEntry> {
        self.entries.get(&(index, sub))
    }

    pub fn get_mut(&mut self, index: u16, sub: u8) -> Option<&mut OdEntry> {
        self.entries.get_mut(&(index, sub))
    }

    pub fn contains_index(&self, index: u16) -> bool {
        let start = (index, 0);
        self.entries
            .range(start..)
            .next()
            .is_some_and(|((i, _), _)| *i == index)
    }

    pub fn u8(&self, index: u16, sub: u8) -> u8 {
        self.get(index, sub).map(OdEntry::as_u8).unwrap_or(0)
    }

    pub fn i8(&self, index: u16, sub: u8) -> i8 {
        self.get(index, sub).map(OdEntry::as_i8).unwrap_or(0)
    }

    pub fn u16(&self, index: u16, sub: u8) -> u16 {
        self.get(index, sub).map(OdEntry::as_u16).unwrap_or(0)
    }

    pub fn i16(&self, index: u16, sub: u8) -> i16 {
        self.get(index, sub).map(OdEntry::as_i16).unwrap_or(0)
    }

    pub fn u32(&self, index: u16, sub: u8) -> u32 {
        self.get(index, sub).map(OdEntry::as_u32).unwrap_or(0)
    }

    pub fn i32(&self, index: u16, sub: u8) -> i32 {
        self.get(index, sub).map(OdEntry::as_i32).unwrap_or(0)
    }

    pub fn set_u8(&mut self, index: u16, sub: u8, v: u8) {
        if let Some(e) = self.get_mut(index, sub) {
            e.set_raw(v as u64);
        }
    }

    pub fn set_i8(&mut self, index: u16, sub: u8, v: i8) {
        if let Some(e) = self.get_mut(index, sub) {
            e.set_raw(v as u8 as u64);
        }
    }

    pub fn set_u16(&mut self, index: u16, sub: u8, v: u16) {
        if let Some(e) = self.get_mut(index, sub) {
            e.set_raw(v as u64);
        }
    }

    pub fn set_i16(&mut self, index: u16, sub: u8, v: i16) {
        if let Some(e) = self.get_mut(index, sub) {
            e.set_raw(v as u16 as u64);
        }
    }

    pub fn set_u32(&mut self, index: u16, sub: u8, v: u32) {
        if let Some(e) = self.get_mut(index, sub) {
            e.set_raw(v as u64);
        }
    }

    pub fn set_i32(&mut self, index: u16, sub: u8, v: i32) {
        if let Some(e) = self.get_mut(index, sub) {
            e.set_raw(v as u32 as u64);
        }
    }

    fn add_at(&mut self, index: u16, sub: u8, entry: OdEntry) {
        self.entries.insert((index, sub), entry);
    }

    fn populate(&mut self, device_name: &str) {
        use Access::{ReadOnly as RO, ReadWrite as RW};
        use PdoDir::{None as PNone, Rpdo as PR, Tpdo as PT};

        // Communication / identification objects.
        self.add_at(
            0x1000,
            0,
            OdEntry::u32("Device Type", RO, PNone, DEVICE_TYPE_PD4_C6018),
        );
        self.add_at(0x1001, 0, OdEntry::u8("Error Register", RO, PT, 0));
        self.add_at(
            0x1003,
            0,
            OdEntry::u8("Pre-defined Error Field", RO, PNone, 0),
        );
        for sub in 1..=10 {
            self.add_at(0x1003, sub, OdEntry::u32("Error Field Entry", RO, PNone, 0));
        }
        self.add_at(
            0x1005,
            0,
            OdEntry::u32("COB-ID SYNC", RW, PNone, 0x0000_0080),
        );
        self.add_at(
            0x1006,
            0,
            OdEntry::u32("Communication Cycle Period", RW, PNone, 0),
        );
        self.add_at(
            0x1007,
            0,
            OdEntry::u32("Synchronous Window Length", RW, PNone, 0),
        );
        self.add_at(
            0x1008,
            0,
            OdEntry::string("Manufacturer Device Name", RO, PNone, device_name),
        );
        self.add_at(
            0x1009,
            0,
            OdEntry::string("Manufacturer Hardware Version", RO, PNone, "1.0"),
        );
        self.add_at(
            0x100A,
            0,
            OdEntry::string("Manufacturer Software Version", RO, PNone, SOFTWARE_VERSION),
        );
        self.add_at(0x100C, 0, OdEntry::u16("Guard Time", RW, PNone, 0));
        self.add_at(0x100D, 0, OdEntry::u8("Live Time Factor", RW, PNone, 0));
        self.add_at(0x1010, 0, OdEntry::u8("Store Parameters", RO, PNone, 4));
        for sub in 1..=4 {
            self.add_at(0x1010, sub, OdEntry::u32("Store Parameters", RW, PNone, 0));
        }
        self.add_at(
            0x1011,
            0,
            OdEntry::u8("Restore Default Parameters", RO, PNone, 4),
        );
        for sub in 1..=4 {
            self.add_at(
                0x1011,
                sub,
                OdEntry::u32("Restore Default Parameters", RW, PNone, 0),
            );
        }
        self.add_at(
            0x1016,
            0,
            OdEntry::u8("Consumer Heartbeat Time", RO, PNone, 1),
        );
        self.add_at(
            0x1016,
            1,
            OdEntry::u32("Consumer Heartbeat Time", RW, PNone, 0),
        );
        self.add_at(
            0x1017,
            0,
            OdEntry::u16("Producer Heartbeat Time", RW, PNone, 0),
        );
        self.add_at(0x1018, 0, OdEntry::u8("Identity Object", RO, PNone, 4));
        self.add_at(0x1018, 1, OdEntry::u32("Vendor-ID", RO, PNone, 0x0000_026C));
        self.add_at(
            0x1018,
            2,
            OdEntry::u32("Product Code", RO, PNone, 0x0000_00BB),
        );
        self.add_at(
            0x1018,
            3,
            OdEntry::u32("Revision Number", RO, PNone, 0x08A5_0000),
        );
        self.add_at(0x1018, 4, OdEntry::u32("Serial Number", RO, PNone, 0));
        self.add_at(
            0x1019,
            0,
            OdEntry::u8("Synchronous Counter Overflow Value", RW, PNone, 0),
        );
        self.add_at(0x1029, 0, OdEntry::u8("Error Behavior", RW, PNone, 0));
        self.add_at(0x1F80, 0, OdEntry::u32("NMT Startup", RW, PNone, 0));
        self.add_at(0x2005, 0, OdEntry::u16("CANopen Baudrate", RW, PNone, 4));
        self.add_at(0x2009, 0, OdEntry::u8("CANopen NodeID", RW, PNone, 1));

        // Manufacturer current / limit-switch / I/O configuration.
        self.add_at(
            0x2031,
            0,
            OdEntry::u32("Maximum Motor Current", RW, PNone, 5400),
        );
        self.add_at(0x203A, 0, OdEntry::u8("Block Detection", RO, PNone, 2));
        self.add_at(
            0x203A,
            1,
            OdEntry::i32("Minimum Current For Block Detection", RW, PNone, 1050),
        );
        self.add_at(
            0x203A,
            2,
            OdEntry::i32("Period Of Blocking", RW, PNone, 200),
        );
        self.add_at(0x203B, 0, OdEntry::u8("Motor Current", RO, PNone, 2));
        self.add_at(0x203B, 1, OdEntry::u32("Rated Current", RO, PNone, 4200));
        self.add_at(
            0x203B,
            2,
            OdEntry::u32("Peak Current Duration", RO, PNone, 1000),
        );
        self.add_at(0x203D, 0, OdEntry::u16("Torque Window", RW, PNone, 10));
        self.add_at(
            0x203E,
            0,
            OdEntry::u16("Torque Window Timeout", RW, PNone, 0),
        );
        self.add_at(
            0x3202,
            0,
            OdEntry::u16("Motor Drive Submode Select", RW, PNone, 0),
        );
        self.add_at(
            0x3240,
            0,
            OdEntry::u8("Digital Inputs Control", RO, PNone, 8),
        );
        for sub in 1..=8 {
            self.add_at(
                0x3240,
                sub,
                OdEntry::u32("Digital Inputs Control", RW, PNone, 0),
            );
        }
        self.add_at(
            0x3242,
            0,
            OdEntry::u8("Digital Input Routing", RO, PNone, 0x20),
        );
        for sub in 1..=0x20 {
            let default = if sub <= 8 { sub } else { 0 };
            self.add_at(
                0x3242,
                sub,
                OdEntry::u8("Digital Input Routing", RW, PNone, default),
            );
        }
        self.add_at(
            0x3700,
            0,
            OdEntry::i16("Following Error Reaction", RW, PNone, 0),
        );
        self.add_at(
            0x3701,
            0,
            OdEntry::i16("Limit Switch Option Code", RW, PNone, -1),
        );

        // CiA 402 drive objects.
        self.add_at(0x6040, 0, OdEntry::u16("Controlword", RW, PR, 0));
        self.add_at(0x6041, 0, OdEntry::u16("Statusword", RO, PT, 0x0240));
        self.add_at(0x6042, 0, OdEntry::i16("Vl Target Velocity", RW, PR, 200));
        self.add_at(0x6043, 0, OdEntry::i16("Vl Velocity Demand", RO, PT, 0));
        self.add_at(
            0x6044,
            0,
            OdEntry::i16("Vl Velocity Actual Value", RO, PT, 0),
        );
        self.add_at(0x6060, 0, OdEntry::i8("Modes Of Operation", RW, PR, 0));
        self.add_at(
            0x6061,
            0,
            OdEntry::i8("Modes Of Operation Display", RO, PT, 0),
        );
        self.add_at(0x6062, 0, OdEntry::i32("Position Demand Value", RO, PT, 0));
        self.add_at(
            0x6063,
            0,
            OdEntry::i32("Position Actual Internal Value", RO, PT, 0),
        );
        self.add_at(0x6064, 0, OdEntry::i32("Position Actual Value", RO, PT, 0));
        self.add_at(
            0x6065,
            0,
            OdEntry::u32("Following Error Window", RW, PNone, 0x100),
        );
        self.add_at(
            0x6066,
            0,
            OdEntry::u16("Following Error Timeout", RW, PNone, 0),
        );
        self.add_at(0x6067, 0, OdEntry::u32("Position Window", RW, PNone, 0));
        self.add_at(
            0x6068,
            0,
            OdEntry::u16("Position Window Time", RW, PNone, 0),
        );
        self.add_at(0x606B, 0, OdEntry::i32("Velocity Demand Value", RO, PT, 0));
        self.add_at(0x606C, 0, OdEntry::i32("Velocity Actual Value", RO, PT, 0));
        self.add_at(0x606D, 0, OdEntry::u16("Velocity Window", RW, PNone, 0));
        self.add_at(
            0x606E,
            0,
            OdEntry::u16("Velocity Window Time", RW, PNone, 0),
        );
        self.add_at(0x606F, 0, OdEntry::u16("Velocity Threshold", RW, PNone, 0));
        self.add_at(
            0x6070,
            0,
            OdEntry::u16("Velocity Threshold Time", RW, PNone, 0),
        );
        self.add_at(0x6071, 0, OdEntry::i16("Target Torque", RW, PR, 0));
        self.add_at(0x6072, 0, OdEntry::u16("Max Torque", RW, PNone, 1000));
        self.add_at(0x6073, 0, OdEntry::u16("Max Current", RW, PNone, 1000));
        self.add_at(0x6074, 0, OdEntry::i16("Torque Demand", RO, PT, 0));
        self.add_at(0x6077, 0, OdEntry::i16("Torque Actual Value", RO, PT, 0));
        self.add_at(0x607A, 0, OdEntry::i32("Target Position", RW, PR, 4000));
        self.add_at(0x607B, 0, OdEntry::u8("Position Range Limit", RO, PNone, 2));
        self.add_at(
            0x607B,
            1,
            OdEntry::i32("Min Position Range Limit", RW, PNone, 0),
        );
        self.add_at(
            0x607B,
            2,
            OdEntry::i32("Max Position Range Limit", RW, PNone, 0),
        );
        self.add_at(0x607C, 0, OdEntry::i32("Home Offset", RW, PR, 0));
        self.add_at(
            0x607D,
            0,
            OdEntry::u8("Software Position Limit", RO, PNone, 2),
        );
        self.add_at(
            0x607D,
            1,
            OdEntry::i32("Min Software Position Limit", RW, PNone, 0),
        );
        self.add_at(
            0x607D,
            2,
            OdEntry::i32("Max Software Position Limit", RW, PNone, 0),
        );
        self.add_at(0x607E, 0, OdEntry::u8("Polarity", RW, PR, 0));
        self.add_at(
            0x607F,
            0,
            OdEntry::u32("Max Profile Velocity", RW, PNone, 0),
        );
        self.add_at(0x6080, 0, OdEntry::u32("Max Motor Speed", RW, PNone, 30000));
        self.add_at(0x6081, 0, OdEntry::u32("Profile Velocity", RW, PR, 500));
        self.add_at(0x6082, 0, OdEntry::u32("End Velocity", RW, PR, 0));
        self.add_at(0x6083, 0, OdEntry::u32("Profile Acceleration", RW, PR, 500));
        self.add_at(0x6084, 0, OdEntry::u32("Profile Deceleration", RW, PR, 500));
        self.add_at(
            0x6085,
            0,
            OdEntry::u32("Quick Stop Deceleration", RW, PNone, 5000),
        );
        self.add_at(0x6086, 0, OdEntry::i16("Motion Profile Type", RW, PNone, 0));
        self.add_at(0x6087, 0, OdEntry::u32("Torque Slope", RW, PNone, 100));
        self.add_at(0x6092, 0, OdEntry::u8("Feed Constant", RO, PNone, 2));
        self.add_at(0x6092, 1, OdEntry::u32("Feed", RW, PNone, 1));
        self.add_at(0x6092, 2, OdEntry::u32("Shaft Revolutions", RW, PNone, 1));
        self.add_at(0x6098, 0, OdEntry::i8("Homing Method", RW, PR, 0x23));
        self.add_at(0x6099, 0, OdEntry::u8("Homing Speed", RO, PNone, 2));
        self.add_at(
            0x6099,
            1,
            OdEntry::u32("Speed During Search For Switch", RW, PR, 50),
        );
        self.add_at(
            0x6099,
            2,
            OdEntry::u32("Speed During Search For Zero", RW, PR, 10),
        );
        self.add_at(0x609A, 0, OdEntry::u32("Homing Acceleration", RW, PR, 500));
        self.add_at(0x60A4, 0, OdEntry::u8("Profile Jerk", RO, PNone, 5));
        for sub in 1..=4 {
            self.add_at(0x60A4, sub, OdEntry::u32("Profile Jerk", RW, PNone, 1000));
        }
        self.add_at(
            0x60A8,
            0,
            OdEntry::u32("SI Unit Position", RW, PNone, 0xFF41_0000),
        );
        self.add_at(
            0x60A9,
            0,
            OdEntry::u32("SI Unit Speed", RW, PNone, 0x0B44_7000),
        );
        self.add_at(0x60C5, 0, OdEntry::u32("Max Acceleration", RW, PNone, 5000));
        self.add_at(0x60C6, 0, OdEntry::u32("Max Deceleration", RW, PNone, 5000));
        self.add_at(
            0x60E8,
            0,
            OdEntry::u8(
                "Additional Gear Ratio - Motor Shaft Revolutions",
                RO,
                PNone,
                2,
            ),
        );
        self.add_at(
            0x60E8,
            1,
            OdEntry::u32("Motor Shaft Revolutions", RW, PNone, 1),
        );
        self.add_at(
            0x60E8,
            2,
            OdEntry::u32("Motor Shaft Revolutions", RW, PNone, 1),
        );
        self.add_at(
            0x60E9,
            0,
            OdEntry::u8("Additional Feed Constant - Feed", RO, PNone, 2),
        );
        self.add_at(0x60E9, 1, OdEntry::u32("Feed", RW, PNone, 1));
        self.add_at(0x60E9, 2, OdEntry::u32("Shaft Revolutions", RW, PNone, 1));
        self.add_at(
            0x60ED,
            0,
            OdEntry::u8(
                "Additional Gear Ratio - Driving Shaft Revolutions",
                RO,
                PNone,
                2,
            ),
        );
        self.add_at(
            0x60ED,
            1,
            OdEntry::u32("Driving Shaft Revolutions", RW, PNone, 1),
        );
        self.add_at(
            0x60ED,
            2,
            OdEntry::u32("Driving Shaft Revolutions", RW, PNone, 1),
        );
        self.add_at(
            0x60EE,
            0,
            OdEntry::u8(
                "Additional Gear Ratio - Driving Shaft Revolutions",
                RO,
                PNone,
                2,
            ),
        );
        self.add_at(
            0x60EE,
            1,
            OdEntry::u32("Driving Shaft Revolutions", RW, PNone, 1),
        );
        self.add_at(
            0x60EE,
            2,
            OdEntry::u32("Driving Shaft Revolutions", RW, PNone, 1),
        );
        self.add_at(
            0x60F2,
            0,
            OdEntry::u16("Positioning Option Code", RW, PNone, 0),
        );
        self.add_at(
            0x60F4,
            0,
            OdEntry::i32("Following Error Actual Value", RO, PT, 0),
        );
        self.add_at(
            0x60F8,
            0,
            OdEntry::u32("Max Slippage", RW, PNone, 0xFFFF_FFFF),
        );
        self.add_at(0x60FD, 0, OdEntry::u32("Digital Inputs", RO, PT, 0));
        self.add_at(0x60FE, 0, OdEntry::u8("Digital Outputs", RO, PNone, 1));
        self.add_at(0x60FE, 1, OdEntry::u32("Physical Outputs", RW, PR, 0));
        self.add_at(0x60FF, 0, OdEntry::i32("Target Velocity", RW, PR, 0));
        self.add_at(
            0x6502,
            0,
            OdEntry::u32("Supported Drive Modes", RO, PNone, 0x0000_03EF),
        );
        self.add_at(
            0x6503,
            0,
            OdEntry::string("Drive Catalogue Number", RO, PNone, device_name),
        );
        self.add_at(
            0x6505,
            0,
            OdEntry::string(
                "Http Drive Catalogue Address",
                RO,
                PNone,
                "https://www.nanotec.com",
            ),
        );
    }
}

/// Communication parameters for one PDO.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdoComm {
    /// Full COB-ID register. Bit 31 is the "PDO invalid" bit.
    pub cob_id: u32,
    pub transmission_type: u8,
    /// In 100 µs units (TPDO only).
    pub inhibit_time: u16,
    /// In milliseconds (TPDO only).
    pub event_timer: u16,
    pub sync_start: u8,
}

impl PdoComm {
    pub fn is_valid(&self) -> bool {
        self.cob_id & (1 << 31) == 0
    }

    pub fn can_id(&self) -> u16 {
        (self.cob_id & 0x7FF) as u16
    }

    pub fn is_sync(&self) -> bool {
        self.transmission_type <= 0xF0
    }

    pub fn is_async(&self) -> bool {
        self.transmission_type >= 0xFE
    }

    pub fn is_rtr_only(&self) -> bool {
        matches!(self.transmission_type, 0xFC | 0xFD)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdoMap {
    pub count: u8,
    /// Encoded mapping entries: `(index << 16) | (sub << 8) | bit_len`.
    pub entries: [u32; 8],
}

impl PdoMap {
    pub fn new(count: u8, entries: &[u32]) -> Self {
        let mut map = [0u32; 8];
        for (i, entry) in entries.iter().enumerate().take(8) {
            map[i] = *entry;
        }
        Self {
            count,
            entries: map,
        }
    }

    pub fn total_bits(&self) -> u32 {
        self.entries
            .iter()
            .take(self.count as usize)
            .take(8)
            .map(|entry| entry & 0xFF)
            .sum()
    }

    pub fn total_bytes(&self) -> usize {
        (self.total_bits() as usize).div_ceil(8)
    }
}

#[derive(Clone, Debug)]
pub struct PdoSet {
    pub comms: [PdoComm; 8],
    pub maps: [PdoMap; 8],
}

impl PdoSet {
    pub fn rpdo_defaults(node_id: u8) -> Self {
        let id = node_id as u32;
        let disabled = PdoComm {
            cob_id: 0x8000_0000,
            transmission_type: 0xFF,
            inhibit_time: 0,
            event_timer: 0,
            sync_start: 0,
        };
        let mut comms = [disabled; 8];
        for (i, comm) in comms.iter_mut().take(4).enumerate() {
            *comm = PdoComm {
                cob_id: 0x200 + 0x100 * i as u32 + id,
                transmission_type: 0xFF,
                inhibit_time: 0,
                event_timer: 0,
                sync_start: 0,
            };
        }
        let mut maps = [PdoMap::new(0, &[]); 8];
        maps[0] = PdoMap::new(2, &[0x6040_0010, 0x6060_0008]);
        maps[1] = PdoMap::new(2, &[0x607A_0020, 0x6081_0020]);
        maps[2] = PdoMap::new(1, &[0x6042_0010]);
        maps[3] = PdoMap::new(1, &[0x60FE_0120]);
        Self { comms, maps }
    }

    pub fn tpdo_defaults(node_id: u8) -> Self {
        let id = node_id as u32;
        let disabled = PdoComm {
            cob_id: 0x8000_0000,
            transmission_type: 0xFF,
            inhibit_time: 0,
            event_timer: 0,
            sync_start: 0,
        };
        let mut comms = [disabled; 8];
        for (i, comm) in comms.iter_mut().take(4).enumerate() {
            *comm = PdoComm {
                cob_id: 0x180 + 0x100 * i as u32 + id,
                transmission_type: 0xFF,
                inhibit_time: 0x64,
                event_timer: 0,
                sync_start: 0,
            };
        }
        let mut maps = [PdoMap::new(0, &[]); 8];
        maps[0] = PdoMap::new(2, &[0x6041_0010, 0x6061_0008]);
        maps[1] = PdoMap::new(1, &[0x6064_0020]);
        maps[2] = PdoMap::new(1, &[0x6044_0010]);
        maps[3] = PdoMap::new(1, &[0x60FD_0020]);
        Self { comms, maps }
    }
}

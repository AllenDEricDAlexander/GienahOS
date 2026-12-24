//! ESP8266EX OTP eFuse Chip ID and Factory MAC Address reader.

#[cfg(not(feature = "qemu"))]
use crate::{reg_read, DPORT_BASE};

#[cfg(not(feature = "qemu"))]
const OTP_MAC0: usize = DPORT_BASE + 0x050;
#[cfg(not(feature = "qemu"))]
const OTP_MAC1: usize = DPORT_BASE + 0x054;
#[cfg(not(feature = "qemu"))]
const OTP_CHIPID: usize = DPORT_BASE + 0x058;

#[derive(Debug, Clone, Copy)]
pub struct ChipInfo {
    pub chip_id: u32,
    pub mac: [u8; 6],
}

impl ChipInfo {
    pub fn read() -> Self {
        #[cfg(feature = "qemu")]
        {
            Self {
                chip_id: 0x82_66EE,
                mac: [0x18, 0xFE, 0x34, 0x82, 0x66, 0xEE],
            }
        }

        #[cfg(not(feature = "qemu"))]
        unsafe {
            let mac0 = reg_read(OTP_MAC0);
            let mac1 = reg_read(OTP_MAC1);
            let raw_id = reg_read(OTP_CHIPID);
            let oui_sel = (mac1 >> 16) & 0xFF;
            let (oui0, oui1, oui2) = match oui_sel {
                0 => (0x18, 0xFE, 0x34),
                1 => (0xAC, 0xD0, 0x74),
                _ => (0x5C, 0xCF, 0x7F),
            };
            let chip_id = ((raw_id & 0xFFFF) << 8) | ((mac0 >> 24) & 0xFF);
            Self {
                chip_id: chip_id & 0x00FF_FFFF,
                mac: [
                    oui0,
                    oui1,
                    oui2,
                    ((mac1 >> 8) & 0xFF) as u8,
                    (mac1 & 0xFF) as u8,
                    ((mac0 >> 24) & 0xFF) as u8,
                ],
            }
        }
    }
}

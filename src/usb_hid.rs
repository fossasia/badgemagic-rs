//! Connect to an LED badge via USB HID

use std::sync::Arc;

use anyhow::{Context, Result};
use hidapi::{DeviceInfo, HidApi, HidDevice};

use crate::protocol::PayloadBuffer;

enum DeviceType {
    // rename if we add another device type
    TheOnlyOneWeSupportForNow,
}

impl DeviceType {
    fn new(info: &DeviceInfo) -> Option<Self> {
        Some(match (info.vendor_id(), info.product_id()) {
            (0x0416, 0x5020) => Self::TheOnlyOneWeSupportForNow,
            _ => return None,
        })
    }
}

/// A discovered USB device
pub struct Device {
    api: Arc<HidApi>,
    info: DeviceInfo,
    type_: DeviceType,
}

impl Device {
    /// Return a list of all usb devies as a string representation
    pub fn list_all() -> Result<Vec<String>> {
        let api = HidApi::new().context("create hid api")?;
        let devices = api.device_list();

        Ok(devices
            .map(|info| {
                format!(
                    "{:?}: vendor_id={:#06x} product_id={:#06x} manufacturer={:?} product={:?}",
                    info.path(),
                    info.vendor_id(),
                    info.product_id(),
                    info.manufacturer_string(),
                    info.product_string(),
                )
            })
            .collect())
    }

    /// Return all supported devices
    pub fn enumerate() -> Result<Vec<Self>> {
        let api = HidApi::new().context("create hid api")?;
        let api = Arc::new(api);

        let devices = api.device_list();
        let devices = devices
            .filter_map(|info| {
                DeviceType::new(info).map(|type_| Device {
                    api: api.clone(),
                    info: info.clone(),
                    type_,
                })
            })
            .collect();

        Ok(devices)
    }

    /// Return the single supported device
    ///
    /// This function returns an error if no device could be found
    /// or if multiple devices would match.
    pub fn single() -> Result<Self> {
        let mut devices = Self::enumerate()?.into_iter();
        let device = devices.next().context("no device found")?;
        anyhow::ensure!(devices.next().is_none(), "multiple devices found");
        Ok(device)
    }

    /// Write a payload to the device
    pub fn write(&self, payload: PayloadBuffer) -> Result<()> {
        let device = self.info.open_device(&self.api).context("open device")?;
        match self.type_ {
            DeviceType::TheOnlyOneWeSupportForNow => {
                write_raw(&device, payload.into_padded_bytes().as_ref())
            }
        }
    }
}

fn write_raw(device: &HidDevice, data: &[u8]) -> Result<()> {
    anyhow::ensure!(
        data.len().is_multiple_of(64),
        "payload not padded to 64 bytes"
    );

    // the device will brick itself if the payload is too long (more then 8192 bytes)
    anyhow::ensure!(data.len() <= 8192, "payload too long (max 8192 bytes)");

    // just to be sure
    assert!(data.len() <= 8192);

    let written: usize;

    #[cfg(windows)]
    {
        let mut total_written = 0;

        for chunk in data.chunks(64) {
            let report = to_report(chunk);
            let n = device.write(&report).context("write payload")?;
            anyhow::ensure!(
                n == report.len(),
                "short write: {n} of {} bytes",
                report.len()
            );
            total_written += chunk.len();
        }

        written = total_written;
    }

    #[cfg(not(windows))]
    {
        written = device.write(data).context("write payload")?;
    }

    anyhow::ensure!(
        written == data.len(),
        "incomplete write: {written} of {} bytes",
        data.len()
    );

    Ok(())
}

/// Build a HID report: report ID 0 followed by up to 64 bytes of data
#[cfg(any(windows, test))]
fn to_report(chunk: &[u8]) -> [u8; 65] {
    let mut report = [0u8; 65];
    report[1..=chunk.len()].copy_from_slice(chunk);
    report
}

#[cfg(test)]
mod test {
    use super::to_report;

    #[test]
    fn full_chunk_follows_report_id() {
        let report = to_report(&[0xab; 64]);
        assert_eq!(report[0], 0);
        assert_eq!(report[1..], [0xab; 64]);
    }

    #[test]
    fn short_chunk_is_zero_padded() {
        let report = to_report(&[1, 2, 3]);
        assert_eq!(report[..4], [0, 1, 2, 3]);
        assert!(report[4..].iter().all(|&byte| byte == 0));
    }
}

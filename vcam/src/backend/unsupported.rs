//! Platforms without a virtual camera backend yet (macOS and Linux).

use std::path::Path;

use super::{Camera, DriverStatus};

const MESSAGE: &str = "the virtual camera is not available on this system yet";

pub fn open_camera(_driver: &Path) -> Result<Box<dyn Camera>, String> {
    Err(MESSAGE.into())
}

pub fn driver_status() -> Result<DriverStatus, String> {
    Err(MESSAGE.into())
}

pub fn install_driver(_driver: &Path) -> Result<(), String> {
    Err(MESSAGE.into())
}

pub fn uninstall_driver() -> Result<(), String> {
    Err(MESSAGE.into())
}

//! The system side of the virtual camera: one backend per operating system.
//!
//! A backend shows one fixed format to camera apps (`WIDTH` x `HEIGHT` at `FPS`). The phone's picture is
//! fitted into it, so apps never see the camera change under them when the phone rotates or switches preset.

use std::path::Path;

/// The camera's format. The Windows filter (`vcam/windows/softcam`, `DShowSoftcam.h`) advertises the same
/// numbers before any sender is running: keep them in step.
pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;
pub const FPS: f32 = 30.0;

/// Bytes in one picture: BGR, 3 bytes per pixel, top row first.
pub const PICTURE_LEN: usize = (WIDTH * HEIGHT * 3) as usize;

pub trait Camera: Send {
    /// Shows one `PICTURE_LEN` picture. Blocks as needed to deliver `FPS` pictures per second.
    fn send(&mut self, picture: &[u8]);
    /// Whether an app (Teams, a browser, ...) has the camera open.
    fn in_use(&self) -> bool;
}

/// Where the camera driver is installed, and whether the system can find it.
pub struct DriverStatus {
    pub installed: bool,
    /// The driver file the system uses.
    pub path: Option<String>,
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
use unsupported as platform;

/// Starts the camera. `driver` is the driver file shipped with the app.
pub fn open_camera(driver: &Path) -> Result<Box<dyn Camera>, String> {
    platform::open_camera(driver)
}

pub fn driver_status() -> Result<DriverStatus, String> {
    platform::driver_status()
}

/// Makes the camera visible to apps for the current user (no administrator rights).
pub fn install_driver(driver: &Path) -> Result<(), String> {
    platform::install_driver(driver)
}

pub fn uninstall_driver() -> Result<(), String> {
    platform::uninstall_driver()
}

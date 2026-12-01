//! Windows: a DirectShow source filter (`softcam.dll`, built from `vcam/windows/softcam`) that shows up as the
//! "LensPipe Camera" webcam in Teams, Meet, Zoom, browsers and OBS. This process is its sender: it writes
//! pictures into the memory the filter reads.
//!
//! The filter is registered for the current user only (HKCU), so installing needs no administrator rights.
//! Only 64-bit apps see it; 32-bit apps would need a 32-bit build registered under WOW6432Node.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use libloading::Library;
use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
use winreg::RegKey;

use super::{Camera, DriverStatus, FPS, HEIGHT, PICTURE_LEN, WIDTH};

/// The filter's class id (`softcam.cpp`).
const CLSID: &str = "{AABBCC6B-761E-43C3-BB72-682E7290AA0D}";
/// DirectShow's "video input device" category: the list apps build their camera menu from.
const VIDEO_INPUT_CATEGORY: &str = "{860BB310-5D01-11d0-BD3B-00A0C911CE86}";
const FRIENDLY_NAME: &str = "LensPipe Camera";

type CreateCamera = unsafe extern "C" fn(i32, i32, f32) -> *mut c_void;
type DeleteCamera = unsafe extern "C" fn(*mut c_void);
type SendFrame = unsafe extern "C" fn(*mut c_void, *const c_void);
type IsConnected = unsafe extern "C" fn(*mut c_void) -> bool;

struct SoftcamCamera {
    handle: *mut c_void,
    delete: DeleteCamera,
    send: SendFrame,
    connected: IsConnected,
    /// Keeps the DLL loaded for as long as the function pointers above are used.
    _library: Library,
}

// The handle is only ever used by the thread that owns the camera.
unsafe impl Send for SoftcamCamera {}

impl Camera for SoftcamCamera {
    fn send(&mut self, picture: &[u8]) {
        debug_assert_eq!(picture.len(), PICTURE_LEN);
        if picture.len() == PICTURE_LEN {
            // SAFETY: `handle` is a live camera, and `picture` holds the WIDTH x HEIGHT x 3 bytes it reads.
            unsafe { (self.send)(self.handle, picture.as_ptr().cast()) };
        }
    }

    fn in_use(&self) -> bool {
        // SAFETY: `handle` is a live camera.
        unsafe { (self.connected)(self.handle) }
    }
}

impl Drop for SoftcamCamera {
    fn drop(&mut self) {
        // SAFETY: `handle` came from scCreateCamera and is deleted exactly once.
        unsafe { (self.delete)(self.handle) };
    }
}

pub fn open_camera(driver: &Path) -> Result<Box<dyn Camera>, String> {
    // SAFETY: loading the DLL runs its DllMain, which only sets up DirectShow's class factory.
    let library = unsafe { Library::new(driver) }
        .map_err(|e| format!("cannot load the camera driver {}: {e}", driver.display()))?;
    // SAFETY: the signatures match `softcam.h`.
    let (create, delete, send, connected) = unsafe {
        let symbol = |name: &[u8]| format!("the camera driver has no {}", String::from_utf8_lossy(&name[..name.len() - 1]));
        (
            *library.get::<CreateCamera>(b"scCreateCamera\0").map_err(|_| symbol(b"scCreateCamera\0"))?,
            *library.get::<DeleteCamera>(b"scDeleteCamera\0").map_err(|_| symbol(b"scDeleteCamera\0"))?,
            *library.get::<SendFrame>(b"scSendFrame\0").map_err(|_| symbol(b"scSendFrame\0"))?,
            *library.get::<IsConnected>(b"scIsConnected\0").map_err(|_| symbol(b"scIsConnected\0"))?,
        )
    };
    // SAFETY: plain arguments.
    let handle = unsafe { create(WIDTH as i32, HEIGHT as i32, FPS) };
    if handle.is_null() {
        return Err("the LensPipe camera is already in use by another LensPipe".into());
    }
    Ok(Box::new(SoftcamCamera { handle, delete, send, connected, _library: library }))
}

fn clsid_path() -> String {
    format!(r"Software\Classes\CLSID\{CLSID}")
}

fn instance_path() -> String {
    format!(r"Software\Classes\CLSID\{VIDEO_INPUT_CATEGORY}\Instance\{CLSID}")
}

/// The path without the `\\?\` prefix `canonicalize` adds, which the COM loader does not accept.
fn plain_path(path: &Path) -> Result<PathBuf, String> {
    let full = std::fs::canonicalize(path).map_err(|e| format!("cannot find {}: {e}", path.display()))?;
    let text = full.to_string_lossy();
    Ok(PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()))
}

pub fn driver_status() -> Result<DriverStatus, String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let server = hkcu
        .open_subkey_with_flags(format!(r"{}\InprocServer32", clsid_path()), KEY_READ)
        .and_then(|key| key.get_value::<String, _>(""));
    let listed = hkcu.open_subkey_with_flags(instance_path(), KEY_READ).is_ok();
    Ok(match server {
        Ok(path) if listed => DriverStatus { installed: Path::new(&path).is_file(), path: Some(path) },
        _ => DriverStatus { installed: false, path: None },
    })
}

pub fn install_driver(driver: &Path) -> Result<(), String> {
    let driver = plain_path(driver)?;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let write = |e: std::io::Error| format!("cannot register the camera: {e}");

    let (class, _) = hkcu.create_subkey(clsid_path()).map_err(write)?;
    class.set_value("", &FRIENDLY_NAME).map_err(write)?;
    let (server, _) = class.create_subkey("InprocServer32").map_err(write)?;
    server.set_value("", &driver.to_string_lossy().as_ref()).map_err(write)?;
    server.set_value("ThreadingModel", &"Both").map_err(write)?;

    let (instance, _) = hkcu.create_subkey(instance_path()).map_err(write)?;
    instance.set_value("CLSID", &CLSID).map_err(write)?;
    instance.set_value("FriendlyName", &FRIENDLY_NAME).map_err(write)?;
    Ok(())
}

pub fn uninstall_driver() -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    for path in [instance_path(), clsid_path()] {
        match hkcu.delete_subkey_all(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot remove the camera: {e}")),
        }
    }
    Ok(())
}

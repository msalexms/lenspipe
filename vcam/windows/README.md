# Windows camera driver

`softcam/` is a copy of [softcam](https://github.com/tshino/softcam) (MIT, commit `fa38d89`): a DirectShow source filter that shows pictures sent by another process as a webcam. LensPipe's helper (`vcam/src/backend/windows.rs`) is the sender. Build it with `npm run build:vcam`.

## Changes from upstream

- **Own identity**, so another softcam user on the PC cannot collide with LensPipe: class id `{AABBCC6B-761E-43C3-BB72-682E7290AA0D}`, camera name **LensPipe Camera**, and the shared-memory and mutex names (`softcam/softcam.cpp`, `softcamcore/FrameBuffer.cpp`).
- **The camera works before any sender exists.** Upstream, an app that opened the camera while no sender was running got an invalid filter. Now the filter offers 1920 × 1080 at 30 fps (`DefaultWidth`, `DefaultHeight`, `DefaultFramerate` in `softcamcore/DShowSoftcam.h`, the same numbers as `vcam/src/backend/mod.rs`), shows black, and picks the sender up as soon as one with that format starts. Without a last image to fall back on, the stream stays black instead of dereferencing a null pointer.
- **Static C runtime** (`/MT`) in the Release x64 configuration, so the DLL needs no Visual C++ redistributable. The upstream post-build copy step and the Debug / Win32 / VS2019 variants are not used.

## Registration

`DllRegisterServer` is not used: it writes to `HKEY_CLASSES_ROOT`, which needs administrator rights. The helper (`lenspipe-vcam install`) writes the same entries under `HKEY_CURRENT_USER\Software\Classes` instead, which DirectShow, Chrome, Teams and Zoom read through the merged view.

Only a 64-bit DLL is built, so only 64-bit apps see the camera. A 32-bit build registered under `WOW6432Node` would cover the rest.

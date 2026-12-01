# Third-party notices

LensPipe is under the GPL-3.0-or-later (see [LICENSE](LICENSE)). The virtual camera includes the following.

## softcam

The Windows camera driver (`vcam/windows/softcam`) is a modified copy of **softcam** by tshino, MIT License, <https://github.com/tshino/softcam>. It contains a copy of the Microsoft DirectShow base classes (MIT, as published in the Windows classic samples). The changes are listed in [vcam/windows/README.md](vcam/windows/README.md). The original license is kept in [vcam/windows/softcam/LICENSE](vcam/windows/softcam/LICENSE).

## VB-CABLE (not included)

The phone microphone is played into the **VB-CABLE** virtual audio cable by VB-Audio Software, if the user has installed it from <https://vb-audio.com/Cable/>. LensPipe does not include or redistribute it; it only plays sound into an output device with "CABLE Input" in its name.

## cpal

The helper plays sound through [cpal](https://github.com/RustAudio/cpal) (Apache-2.0), and uses other Rust crates listed in `vcam/Cargo.lock`.

## FFmpeg

The Windows installer ships `ffmpeg.exe`, used to decode the phone's video. It is the 9.1 "essentials" build from gyan.dev, which is licensed under the **GNU GPL v3** and built from the FFmpeg source:

- Release: <https://github.com/GyanD/codexffmpeg/releases/tag/9.1>
- FFmpeg source and license: <https://ffmpeg.org/> · <https://ffmpeg.org/legal.html>

LensPipe runs it as a separate program and does not link against it.

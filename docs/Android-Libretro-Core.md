# Android Libretro Core

The HyperScanEmu libretro core runs on Android and works with most RetroArch
based frontends.

## Install in RetroArch on Android

### Via Online Updater (when available)

1. Open RetroArch
2. **Main Menu → Online Updater → Core Downloader**
3. Select **Mattel - HyperScan (HyperScanEmu)**
4. Load the core from **Main Menu → Load Core**

Update later with **Online Updater → Update Installed Cores**.

### Manual installation

1. Download `hyperscan-emu-android-libretro.tar.gz` from the
   [nightly builds](https://github.com/AloysHF/HyperScanEmu/releases/tag/nightly-build).
   It contains builds for `arm64-v8a`, `armeabi-v7a`, `x86`, and `x86_64`.
2. Extract the `hyperscanemu_libretro_android.so` for your device ABI
   (usually `arm64-v8a`) into the Downloads directory configured in
   RetroArch under **Settings → Directory → Downloads**.
3. Open **Main Menu → Load Core → Install or Restore a Core** and select
   the extracted library. RetroArch installs it in its core directory.
4. Choose the installed core in **Load Core**. Open a BIN, single-track CUE,
   or ZIP through **Load Content**. For a CUE/BIN ZIP, select **Load Archive**.

Current builds start through HLE without BIOS files. RetroArch needs storage
access to read disc images.

## Build the Android core locally

Requires the [Android NDK](https://developer.android.com/ndk) and
[`cargo-ndk`](https://github.com/bbqsrc/cargo-ndk):

```bash
cargo install cargo-ndk
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
export ANDROID_NDK_HOME=/path/to/android-ndk

cargo ndk -t arm64-v8a -t armeabi-v7a -t x86 -t x86_64 --platform 21 \
  build -p hyperscanemu-libretro --release
```

Each ABI produces `libhyperscanemu.so`. Rename it to
`hyperscanemu_libretro_android.so` when installing. The release workflow packages
these automatically.

## RetroDroid

The same core ships inside [RetroDroid](https://github.com/AloysHF/RetroDroid),
the all-in-one Android app for this emulator family. RetroDroid loads
`libhyperscanemu.so` directly (no RetroArch required) and reads the neighbouring
`android.json` for the system profile: display names, content extensions,
virtual-controller preset and orientation.

Rules the core follows for any Android host:

- The core boots through HLE from the selected disc package.
- Load failures are reported with `RETRO_ENVIRONMENT_SET_MESSAGE` and the log,
  never as a silent `false`.
- Panics are caught at the C ABI boundary, so a bad frame cannot kill the host.
- Save states use the version 2 `HSEM` format with HLE service state.
- Cores are linked with 16 KB page alignment for Android 15 devices.
- The core exposes one 120-byte RFID image as save RAM. The frontend
  handles file persistence.

## Notes

- RetroArch 1.22.2 on an Android 15 x86_64 emulator loaded the retail
  Spider-Man ZIP and rendered its startup animation without BIOS files.
- Card image selection and atomic card saving remain frontend responsibilities.
- Headless diagnostics (`--inspect`, `--trace`, headless frame runs) are desktop
  standalone features and are not part of the Android core.

# Cross-build and run Loupe for Windows from Linux, with no system changes.
#
# One-time setup (all under ~/.cache/loupe-win, no root):
#   rustup-init with RUSTUP_HOME/CARGO_HOME there, toolchain 1.99.1, targets
#   x86_64-pc-windows-gnullvm and x86_64-pc-windows-msvc; llvm-mingw (ucrt, ubuntu x86_64)
#   unpacked there; Arch's wine package unpacked into ./wine.
#
# Then: source checks/windows/env.sh
#   cargo build --release --locked --target x86_64-pc-windows-gnullvm
#   cargo test  --release --locked --target x86_64-pc-windows-gnullvm -p loupe-core
# Tests and binaries run under wine through the cargo runner. Wine never sees the real desktop:
# DISPLAY and WAYLAND_DISPLAY are unset and its graphics drivers are disabled.
# Use a separate CARGO_TARGET_DIR per checkout (see CONTRIBUTING: stale shared targets).
W=${LOUPE_WIN:-$HOME/.cache/loupe-win}
export RUSTUP_HOME=$W/rustup CARGO_HOME=$W/cargo
export PATH=$W/cargo/bin:$(echo $W/llvm-mingw-*/bin):$PATH
export CC_x86_64_pc_windows_gnullvm=x86_64-w64-mingw32-clang
export AR_x86_64_pc_windows_gnullvm=llvm-ar
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=x86_64-w64-mingw32-clang
export WINEPREFIX=${WINEPREFIX:-$W/prefix} WINEDEBUG=-all WINE=$W/wine/usr/bin/wine
export WINEDLLOVERRIDES="winex11.drv,winewayland.drv,winemac.drv=d"
export WINEPATH="$(echo $W/llvm-mingw-*/x86_64-w64-mingw32/bin)"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUNNER="env -u DISPLAY -u WAYLAND_DISPLAY $WINE"
unset DISPLAY WAYLAND_DISPLAY
# Link the C runtime and libunwind statically, so the program and test binaries (and the
# programs tests spawn) run under wine without libunwind.dll on any search path.
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS="-C target-feature=+crt-static"

# FoxyCat softbuffer patch

Vendored `softbuffer` 0.4.8 (upstream: https://github.com/rust-windowing/softbuffer,
license MIT OR Apache-2.0; license texts kept alongside this note).

Single local change: `src/backends/wayland/buffer.rs` creates Wayland `wl_shm`
buffers with `wl_shm::Format::Argb8888` instead of upstream's hardcoded
`Xrgb8888`, so the iced tiny-skia CPU path can present genuinely transparent
rounded layer-shell surfaces (SPEC-SHELL-001 FR-SHELL-031). The crate is wired
through `[patch.crates-io]` in `foxycat-shell/Cargo.toml`; remove it once
upstream exposes alpha buffers or iced_exwlshell provides an alpha path.

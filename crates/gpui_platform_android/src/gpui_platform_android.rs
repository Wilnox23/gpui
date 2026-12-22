//! Android backend for GPUI.
//!
//! GPUI's main thread is Android's UI thread. A thin Java layer (`java/dev/gpui/android`) owns the
//! activity, the surface and the keyboard connection, and calls the `native*` functions of
//! [`bridge`], always on that thread. Calls into Java that could call back while GPUI is updating
//! are posted on the Java side.
//!
//! The application is a `cdylib` that defines
//! `#[unsafe(no_mangle)] pub extern "Rust" fn gpui_android_main()`, called once, when the first
//! surface exists. It must start GPUI with `Application::run_embedded` and keep the handle.

pub mod text_diff;

#[cfg(target_os = "android")]
mod bridge;
#[cfg(target_os = "android")]
mod dispatcher;
#[cfg(target_os = "android")]
mod keys;
#[cfg(target_os = "android")]
mod logger;
#[cfg(target_os = "android")]
mod platform;
#[cfg(target_os = "android")]
mod window;

#[cfg(target_os = "android")]
pub use bridge::{cache_dir, files_dir};
#[cfg(target_os = "android")]
pub use platform::AndroidPlatform;

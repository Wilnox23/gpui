//! `log` and panics to logcat.

use std::ffi::CString;

struct Logcat;

impl log::Log for Logcat {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // These libraries are very talkative below warnings.
        let talkative = ["wgpu", "naga", "iroh", "noq", "mainline", "tracing::span"];
        metadata.level() <= log::Level::Warn
            || (metadata.level() <= log::Level::Info
                && !talkative
                    .iter()
                    .any(|name| metadata.target().starts_with(name)))
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let priority = match record.level() {
                log::Level::Error => ndk_sys::android_LogPriority::ANDROID_LOG_ERROR,
                log::Level::Warn => ndk_sys::android_LogPriority::ANDROID_LOG_WARN,
                _ => ndk_sys::android_LogPriority::ANDROID_LOG_INFO,
            };
            write(priority, &format!("{}: {}", record.target(), record.args()));
        }
    }

    fn flush(&self) {}
}

fn write(priority: ndk_sys::android_LogPriority, message: &str) {
    if let Ok(message) = CString::new(message.replace('\0', " ")) {
        // SAFETY: both strings are NUL-terminated and outlive the call.
        unsafe {
            ndk_sys::__android_log_write(priority.0 as _, c"gpui".as_ptr(), message.as_ptr());
        }
    }
}

pub(crate) fn init() {
    if log::set_logger(&Logcat).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
    }
    std::panic::set_hook(Box::new(|info| {
        // Android logs the stack of the crash that follows; `ndk-stack` gives it its names back.
        write(
            ndk_sys::android_LogPriority::ANDROID_LOG_FATAL,
            &info.to_string(),
        );
    }));
}

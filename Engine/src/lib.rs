#![allow(dead_code, unused_imports)]
mod engine;
mod paths;
mod log {
    pub fn elapsed_ms() -> u64 {
        0
    }
    pub fn log(_: impl AsRef<str>) {}
    pub fn redact(_: &str) -> &'static str {
        "[private]"
    }
}
pub mod mobile;
mod web;

mod engine;
mod paths;
mod log {
    pub fn elapsed_ms() -> u64 {
        0
    }
    pub fn log(_: impl AsRef<str>) {}
}
pub mod mobile;
mod web;

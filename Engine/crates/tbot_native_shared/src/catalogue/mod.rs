pub const LIVE: &[&str] = &[
    "AList",
    "Knaben",
    "Mini4k",
    "BitSearch API",
    "BT4G",
    "LimeTorrents",
    "SeedHub",
    "Torrent Claw (VIP)",
    "WatchSoMuch",
    "Torrentela",
];
pub const LOCAL: &[&str] = &[];
pub const ADDITIONAL_SOURCES: [&str; 2] = ["WatchSoMuch", "Torrentela"];
pub fn names() -> Vec<&'static str> {
    LIVE.iter().chain(LOCAL).copied().collect()
}

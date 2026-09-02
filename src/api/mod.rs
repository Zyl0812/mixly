mod bilibili;
mod client;

pub use bilibili::{canonical_id, has_explicit_page, parse_canonical_id, VideoPart, VideoParts};
pub use client::{bilibili_part_song, should_load_after_eof, ApiClient, QrLoginUpdate};

mod bilibili;
mod client;

pub use bilibili::{canonical_id, has_explicit_page, VideoPart, VideoParts};
pub use client::{bilibili_part_song, should_load_after_eof, ApiClient};

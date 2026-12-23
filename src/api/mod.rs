mod bilibili;
mod client;
mod share_link;

pub use bilibili::{canonical_id, has_explicit_page, parse_canonical_id, VideoPart, VideoParts};
pub use client::{bilibili_part_song, should_load_after_eof, ApiClient, OnlinePlaylist};
pub use share_link::{looks_like_playlist_link, parse_playlist_link, PlaylistRef};

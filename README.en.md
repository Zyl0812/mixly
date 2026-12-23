<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.png">
    <img src="assets/logo.png" alt="mixly logo" width="160">
  </picture>
</p>

<h1 align="center">mixly</h1>

<p align="center">Lightweight <strong>CLI / TUI</strong> music player written in Rust — drivable straight from a conversation.</p>

<p align="center">
  <img alt="language" src="https://img.shields.io/badge/rust-2021-orange?logo=rust">
  <img alt="license" src="https://img.shields.io/badge/license-MIT-blue">
</p>

<p align="center"><a href="README.md">简体中文</a> | <strong>English</strong></p>

## What's new in 0.5.0

- **Start a track in the TUI and skip it from a conversation.** The CLI and TUI publish the same playback state. Use `mixly control pause`, `resume`, or `next` from another terminal to control the active queue.
- **Select search results as they arrive.** Each platform reports its own progress. The now-playing view displays album art, and keyboard help adapts to narrow windows.
- **A compact Claude Code music row** shows track progress and adds the current lyric when space allows. Agents can use `search --json`, `parts --json`, and `playlist show --json` to get IDs they can pass directly to playback commands.

```text
♫ Paper Lanterns · The Quiet Hours  ━━━━━━━━━━━━────────────  02:14 / 04:29
╰ We hung our wishes on a wire
```

Mix tracks from Netease, QQ Music, Bilibili, and local files in one playlist. Playback uses mpv. Both online API requests and audio streams use the configured proxy. [TUI player screenshot](assets/screenshots/tui.png)

## Install (Windows x86_64)

You can also ask Claude Code to install Mixly 0.5.0 from the README at https://github.com/Zyl0812/mixly and enable the music status line.

Run in PowerShell 5.1 or later. Exit any running Mixly playback or TUI session before upgrading.

```powershell
irm https://raw.githubusercontent.com/Zyl0812/mixly/v0.5.0/install.ps1 | iex
mixly --version    # mixly 0.5.0
mixly tui
```

The installer verifies the release ZIP's SHA-256 and the executable's version, installs `mixly.exe` in `%LOCALAPPDATA%\Programs\mixly`, and adds the directory to your user PATH. If mpv is missing, it tries winget or Scoop. Reopen other terminals before checking `mixly --version` there.

**Install or upgrade from a local ZIP.** Put the matching `install.ps1`, ZIP, and `.sha256` in one directory and run the following command there. The installer checks a local ZIP against its companion `.sha256` when present. Both installation methods verify the executable's version. Mixly continues to use your existing playlists, sign-in data, and themes. [Windows release assets](https://github.com/Zyl0812/mixly/releases/tag/v0.5.0)

```powershell
.\install.ps1 -ArchivePath .\mixly-x86_64-pc-windows-msvc.zip
```

### Claude Code and other agents

For the music status line, run `mixly statusline install` after installing the executable. Start playback and check the output with `mixly status --claude`. To play tracks or manage playlists through conversation, also install the Claude Code plugin.

```powershell
claude plugin marketplace add Zyl0812/mixly --scope user
claude plugin install mixly@mixly --scope user
```

For an existing public marketplace installation, use the following update commands. Then run `/reload-plugins` in Claude Code or restart the session.

```powershell
claude plugin marketplace update mixly
claude plugin update mixly@mixly --scope user
```

For Codex, Grok, or pi, run `mixly skill install codex --global` with the appropriate agent name. To upgrade an embedded skill, repeat the original install command. If the installer reports different file contents, back up any customizations before choosing `--force`. A global pi installation also installs the playback widget. Run `/reload` in pi, then use `/mixly-status`. [Agent skill](#agent-skill)

## Usage

### Login

Log in first: without it QQ usually returns no stream URL, and Bilibili search is skipped. You always scan the QR code yourself — the agent only brings it up, never scans for you and never reads your tokens.

**Tell Claude Code:**

> Log me into QQ Music

**Or run the commands yourself:**

```bash
mixly login --platform qq                    # one platform per run: netease | qq | bilibili
mixly logout --platform bilibili             # deletes local credentials
```

### Play something

**Tell Claude Code:**

> Play 晴天 by Jay Chou
>
> I don't know what to listen to — play me something

**Or run the commands yourself:**

```bash
mixly search "海阔天空" --platform all
mixly play "晴天"                            # play by song name
mixly play qq <song_id>                      # exact: platform + id
mixly play bilibili BV1xx411c7mD             # BV id / av id / video URL
mixly parts BV1xx411c7mD                     # multi-part video: list parts (no./title/length/id)
mixly play bilibili BV1xx411c7mD:p3          # play part 3 only (copy the id from `parts`)
mixly play bilibili BV1xx411c7mD --all-parts # multi-part video: play all, no prompt
```

What a multi-part video (collection, full album, full-length live) does by default:

- typed in a terminal → lists every part and **stops to ask**: Enter / `a` plays them all,
  a number starts from that part, `q` cancels;
- in a script, an agent, or any non-interactive environment → no prompt, **all parts in order**;
- to play one part only, use `BV...:pN` or add `?p=N` to the URL — neither triggers the flow above;
- `--all-parts` only skips the prompt; without it you still get every part.

### Manage playlists

**Tell Claude Code:**

> Make a playlist called "test" and add these five Jay Chou songs
>
> Drop the third track from the test playlist, then shuffle it

**Or run the commands yourself:**

```bash
mixly playlist create "test"
mixly playlist add "test" qq <id> --name "晴天" --artist "周杰伦"
mixly playlist show "test"                   # shows indices, 0-based
mixly playlist remove "test" 2
mixly playlist move "test" 2 0
mixly playlist play "test" --random --loop
mixly playlist list                          # also: rename / delete
mixly playlist import "<share link>" --name Commute   # import a NetEase / QQ Music playlist or chart
```

### Import local music

**Tell Claude Code:**

> Import the music folder on my D: drive

**Or run the commands yourself:**

```bash
mixly playlist create "Local"                # once, if the playlist does not exist
mixly local import D:\Music --playlist "Local"
mixly local list
mixly local remove <path>                    # removes from the library, not from disk
```

A `.lrc` file with the same name next to the audio (UTF-8 / UTF-16 / GBK) is used for lyrics.

### Preferred search platform

```bash
mixly config prefer netease                  # persisted, defaults to qq
mixly --prefer qq search "晴天"               # this run only
mixly config show
```

### Playback status line

Playback started with `mixly play`, `mixly playlist play`, or `mixly tui` publishes the current song, position, pause state and lyric to `%APPDATA%\mixly\config\now-playing.json`, including while paused. The Claude Code status line reads it once per second without using model tokens.

```bash
mixly status --json      # machine-readable state (empty when nothing is playing)
mixly status --watch     # line-delimited JSON stream (null when nothing is playing) for extensions
mixly status --claude    # render the Claude Code status line
mixly statusline install # install / repair the status line on its own
```

The music row shows `♫` during playback and `‖` while paused. As the window narrows, the progress bar gives way first, then the artist and title shrink to preserve elapsed time. At 44 columns by 24 rows or larger, the current lyric appears on a second row during playback. Tracks of unknown length show elapsed time only. Heavy and light strokes keep the bar readable with `NO_COLOR`.

If a `statusLine` already exists, the installer prepends `mixly status --claude`: playback on top, the original output below. The original object is backed up to `~/.claude/mixly-statusline-backup.json` and restored exactly on uninstall; a later-edited config is protected by default, and `--force` strips only the Mixly prefix.

### Control and JSON output

Only one playback session (CLI `play` or `mixly tui`) runs at a time; starting another fails without interrupting the current one. Control the running session with `control`:

```bash
mixly control pause            # pause (repeating it is a no-op)
mixly control resume           # resume
mixly control next             # next track in the queue
mixly control pause --json     # one-line JSON reply: ok / code (no_session, at_end, …) / paused / changed
mixly search "晴天" --json     # per-platform status=ok|not_logged_in|error + songs with platform/id/title/artists
mixly parts BV1xx411c7mD --json
mixly playlist show "Commute" --json
```

With `--json`, stdout carries only JSON; fields and exit codes are documented in [`skills/mixly/references/agent-cli.md`](skills/mixly/references/agent-cli.md).

### TUI

```bash
mixly tui
```

| Key | Action |
| --- | --- |
| `j` / `k` | Move |
| `Tab` / `[` `]` | Switch playlist (toggles focus while the parts panel is open; `⇧Tab` also goes back) |
| `Enter` | Play selection |
| `Space` | Pause / resume |
| `Ctrl+↑` / `Ctrl+↓` | Move the selected song up / down in the playlist |
| `n` / `b` | Next / previous |
| `/` | Search |
| `a` | Add the selected search hit / part to a playlist (playlist picker, Enter to confirm; no-op in the playlist list) |
| `p` | Bilibili multi-part panel (focused on open, Enter plays a part, `a` adds one part, `Ctrl+a` adds all, Tab back to main list) |
| `o` / `e` | Play the selected song (or part) next / append it to the queue |
| `c` / `r` | New playlist (paste a NetEase / QQ Music playlist link to import it) / rename |
| `d` | Delete the selected song from the playlist (no-op on search hits) |
| `x` | Delete the current playlist (press again within 3s to confirm) |
| Right click | Context menu: song row = play / delete / reorder, playlist tab = delete playlist, search hit = play / add to playlist |
| `+` / `-` | Volume |
| `h` / `l` | Seek ±5s |
| `m` | Cycle play mode (or left-click "模式" to cycle, right-click for the mode menu) |
| `u` | Play queue overlay (parts of one video collapse into a tree) |
| `v` | List view / now-playing view |
| `i` | Login status (account / token expiry, live check for Bilibili) |
| `t` | Show / hide the lyric translation |
| `s` | Settings: preferred platform, loudness normalization, lyric translation (proxy and quality are read-only) |
| `?` / `F1` | All shortcuts (single column in narrow windows, scroll with `j` / `k` or the wheel; the "? 帮助" entry at the right end of the bottom bar is clickable too) |
| `Esc` | Close the parts panel / leave search results / quit |
| `q` | Quit |

Mouse: click selects a song, part or playlist tab, double-click plays; the wheel scrolls lists and
overlays; the progress bar is clickable and draggable; so are the volume cells; right click as above.

The bottom bar follows the current focus (playlist / search results / parts panel / now-playing) and always keeps the "? 帮助" entry, however narrow the window.

Search results arrive per platform: whichever answers first is shown first, with per-platform progress on the right of the tab row. Early results are playable right away; results from the preferred platform still sort first when they arrive later, and a song you have already selected stays selected.

On terminals with bracketed paste, the search and playlist-name fields accept a whole paste and join multiple lines into one. Mixly ignores a framed paste outside these fields. On older consoles that send pasted text as keystrokes, open the input field first.

Moving past the last search result loads the next page. Playing a search result inserts it into the current queue, which continues afterwards; playing from a playlist replaces the queue with that playlist.

The next track is fetched ahead of time, so track changes are close to gapless (for Bilibili only the link is resolved, nothing is downloaded). Playlist edits made from the command line or an agent show up in a running TUI automatically.

Reopening the TUI restores the last queue, play mode and position, paused; press Space to continue (stored in `queue.json` in the config directory).

The now-playing view shows the album cover of the current song (downloaded in the background through the configured proxy); without a cover, on a failed download or in a narrow window it falls back to the built-in logo or text only.

## Agent skill

mixly ships [`skills/mixly/SKILL.md`](skills/mixly/SKILL.md) (plus the reference `references/agent-cli.md`, installed and removed with it), embedded in `mixly.exe`. Drop it into an AI coding agent and you get the conversational usage shown above — the agent runs the same `mixly` commands under the hood and never touches mixly's source.

```powershell
mixly skill install claude --global               # or codex / grok / pi; user directory, all projects
mixly skill install claude --project              # current directory only
mixly skill path codex --global
mixly skill uninstall codex --global
```

Claude Code users can just use the public marketplace from [Install](#install-windows-x86_64) above (it installs both the complete `mixly` skill and the status-line `play` skill); `mixly skill install claude --global` is the local install of the embedded plugin. **Pick one** — do not install both `mixly@mixly` and `mixly@mixly-local`.

Install and uninstall refuse to replace a modified file; pass `--force` only when you intend to overwrite or remove it. Restart the agent if it does not detect the new skill.

The skill spells out the guardrails, so the agent won't make a mess:

- CLI only — it never launches `mixly tui` (the interactive UI would block it)
- Playback is always backgrounded — no waiting out a whole song in the foreground; pause/resume/skip go through `mixly control`, never a second `play`
- Results are read with `--json`, and songs are played / added by their exact `platform` + `id`
- Login requires *you* to scan the QR code; the agent won't pretend it's signed in, and never pastes token contents into the conversation
- Has a recovery path for the usual failures: empty stream URL → tells you to `login` or switches platform; no search hits → suggests `--proxy` or a shorter query; mpv errors → tells you to install mpv

## Configuration

Config directory (via `directories` crate):

| OS | Path |
| --- | --- |
| Windows | `%APPDATA%\mixly\config\` |
| Linux | `~/.config/mixly/` |
| macOS | `~/Library/Application Support/mixly/` |

`settings.json` example:

```json
{
  "general": {
    "quality": "Exhigh",
    "preferred_platform": "qq"
  },
  "proxy": {
    "enabled": false,
    "url": "socks5://127.0.0.1:7890"
  },
  "player": { "mpv_path": "mpv", "normalize": false },
  "theme": "organic",
  "ui": {
    "reduce_motion": false,
    "cover": "auto",
    "lyric_translation": true
  }
}
```

`quality`: Standard | Higher | Exhigh | Lossless; `preferred_platform`: qq | netease | bilibili.

Set `player.normalize` to `true` for loudness normalization, which brings platforms and albums to a similar volume (EBU R128, -16 LUFS). It slightly compresses the dynamic range and is off by default; toggle it any time with `s` in the TUI.

`ui` (the whole section is optional): `lyric_translation` shows the translation below the current lyric line when the platform provides one; set `reduce_motion` to `true` to turn off the lyric / track-change / popup transitions, the spinner and the title marquee; `cover` controls the album cover on the now-playing view: `auto` (default — kitty graphics protocol in kitty / ghostty; other terminals are queried once at startup and get the real image via sixel if they report support, e.g. Windows Terminal 1.22+; otherwise, and inside tmux / screen, colored character cells); the cover grows when the window is wide enough | `blocks` (always half-block cells) | `sextant` (always 2×3 sextant cells, three times the detail of half blocks; needs a terminal or font with the Unicode "Symbols for Legacy Computing" glyphs, built into Windows Terminal 1.25+) | `kitty` (always the kitty graphics protocol) | `sixel` (always sixel; the cover is garbled if the terminal does not support it) | `off` (always the built-in logo).

TUI theme: `theme` points to `theme/<name>.theme.toml` under the config directory. On first run the template `theme/organic.theme.toml` is written out — copy and rename it to customize; override only the colors you want (`[colors]`, 14 `#rrggbb` fields), the rest fall back to the built-in organic palette.

Tokens are stored separately as `netease_token.json` / `qq_token.json` / `bilibili_token.json` (Bilibili stores only minimal Cookie fields). The playback snapshot lives in `now-playing.json` and contains no tokens or URLs.

## Bilibili notes and limits

- Plays **audio from ordinary UGC videos only** (DASH audio stream): no video track, no download, no transcode, no export.
- Login is always QR with your own account; credentials stay local and never hit logs.
- Unsupported: Bangumi/PGC, courses, paid content, live streams; no bypassing of VIP/region/DRM limits; Dolby/Hi-Res tracks; auto-renewal (re-scan QR when expired).
- Picks the highest ordinary audio bandwidth your account is allowed, with no quality-tier mapping; tracks are never fully prefetched — streaming with Range only.
- The web API integration is experimental and may break as the platform changes; failures only affect Bilibili, not Netease/QQ/local.

## Proxy

**Tell Claude Code:**

> Search 海阔天空 through the socks5://127.0.0.1:7890 proxy

**Or run the command yourself:**

```bash
mixly --proxy socks5://127.0.0.1:7890 search "海阔天空"
```

For a persistent setting, write it into `proxy` in `settings.json` (see [Configuration](#configuration)) — you can also just ask Claude Code to edit that file.

Priority: `--proxy` > `settings.json proxy` > `ALL_PROXY`/`HTTPS_PROXY`/`HTTP_PROXY` > direct.

Audio always goes through mixly's local relay (`127.0.0.1:<ephemeral>/current`), so SOCKS5 and HTTPS CDN work even when mpv/FFmpeg cannot use SOCKS. The API clients and audio relay use the same resolved proxy.

## License

MIT (see `license` in [Cargo.toml](Cargo.toml)).

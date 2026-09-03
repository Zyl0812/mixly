/**
 * Mixly Now Playing Extension
 *
 * Reads %APPDATA%\mixly\config\now-playing.json (written every 400ms by
 * `mixly play`) and shows song / progress / lyric in a widget below the
 * editor. Mirrors the Rust renderer in src/status.rs (render_claude_status),
 * but colors come from the pi theme instead of hardcoded ANSI.
 *
 * Commands:
 *   /mixly-status          — show current state
 *   /mixly-status on|off   — enable / disable the widget
 *   /mixly-status top|bottom — placement above / below the editor
 *
 * Env override: MIXLY_NOW_PLAYING — custom path to now-playing.json.
 */

import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import type {
	ExtensionAPI,
	ExtensionContext,
	Theme,
} from "@earendil-works/pi-coding-agent";

// Keep in sync with src/status.rs
const STALE_MS = 3000;
const TRACK_MAX = 28;
const TRACK_MIN_TWO_LINE = 12;
const REFRESH_MS = 1000;
const WIDGET_KEY = "mixly-status";

interface NowPlaying {
	version: number;
	pid: number;
	updated_at_ms: number;
	platform: string;
	song_id: string;
	title: string;
	artists: string[];
	position_secs: number;
	duration_secs: number;
	paused: boolean;
	lyric?: string | null;
}

function nowPlayingPath(): string {
	if (process.env.MIXLY_NOW_PLAYING) return process.env.MIXLY_NOW_PLAYING;
	if (process.platform === "win32") {
		const appData = process.env.APPDATA ?? join(homedir(), "AppData", "Roaming");
		return join(appData, "mixly", "config", "now-playing.json");
	}
	if (process.platform === "darwin") {
		return join(
			homedir(),
			"Library",
			"Application Support",
			"mixly",
			"now-playing.json",
		);
	}
	const xdg = process.env.XDG_CONFIG_HOME ?? join(homedir(), ".config");
	return join(xdg, "mixly", "now-playing.json");
}

// ── display-width helpers (CJK = 2 cells) ─────────────────────────────

function charWidth(cp: number): number {
	// East Asian Wide / Fullwidth ranges (good enough for song titles & lyrics)
	if (
		(cp >= 0x1100 && cp <= 0x115f) || // Hangul Jamo
		(cp >= 0x2e80 && cp <= 0xa4cf) || // CJK radicals .. Yi
		(cp >= 0xac00 && cp <= 0xd7a3) || // Hangul syllables
		(cp >= 0xf900 && cp <= 0xfaff) || // CJK compat ideographs
		(cp >= 0xfe30 && cp <= 0xfe6f) || // CJK compat forms
		(cp >= 0xff00 && cp <= 0xff60) || // Fullwidth forms
		(cp >= 0xffe0 && cp <= 0xffe6) ||
		(cp >= 0x20000 && cp <= 0x3fffd)
	) {
		return 2;
	}
	return 1;
}

function strWidth(s: string): number {
	let w = 0;
	for (const ch of s) w += charWidth(ch.codePointAt(0)!);
	return w;
}

function trunc(s: string, max: number): string {
	if (max <= 0) return "";
	let w = 0;
	let out = "";
	for (const ch of s) {
		const cw = charWidth(ch.codePointAt(0)!);
		if (w + cw > max) break;
		out += ch;
		w += cw;
	}
	return out;
}

// ── formatting (mirrors src/status.rs) ────────────────────────────────

function fmtTime(secs: number): string {
	if (!Number.isFinite(secs) || secs < 0) return "--:--";
	const t = Math.floor(secs);
	const h = Math.floor(t / 3600);
	const m = Math.floor((t % 3600) / 60);
	const s = t % 60;
	const mm = String(m).padStart(2, "0");
	const ss = String(s).padStart(2, "0");
	return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

function percent(pos: number, dur: number): number {
	if (!Number.isFinite(pos) || !Number.isFinite(dur) || dur <= 0) return 0;
	return Math.round(Math.min(1, Math.max(0, pos / dur)) * 100);
}

function renderTrack(
	pos: number,
	dur: number,
	n: number,
): { filled: string; rest: string } {
	if (n <= 0) return { filled: "", rest: "" };
	const progress =
		Number.isFinite(pos) && Number.isFinite(dur) && dur > 0
			? Math.min(1, Math.max(0, pos / dur))
			: 0;
	const cursor = Math.min(n - 1, Math.round(progress * (n - 1)));
	let filled = "";
	let rest = "";
	for (let i = 0; i < n; i++) {
		if (i < cursor) filled += "━";
		else if (i === cursor) filled += "●";
		else rest += "━";
	}
	return { filled, rest };
}

async function readNowPlaying(path: string): Promise<NowPlaying | null> {
	try {
		const data = await readFile(path, "utf8");
		const np = JSON.parse(data) as NowPlaying;
		if (Date.now() - np.updated_at_ms > STALE_MS) return null;
		return np;
	} catch {
		return null;
	}
}

// ── extension ─────────────────────────────────────────────────────────

export default function (pi: ExtensionAPI) {
	let timer: ReturnType<typeof setInterval> | undefined;
	let enabled = true;
	let placement: "aboveEditor" | "belowEditor" = "belowEditor";
	let lastLinesKey = "";
	let lastCtx: ExtensionContext | undefined;

	function buildLines(np: NowPlaying, columns: number, theme: Theme): string[] {
		const cols = Math.max(1, columns);
		const artists = np.artists.length > 0 ? ` — ${np.artists.join("、")}` : "";
		const song = `♫ ${np.title}${artists}`;
		const durText =
			Number.isFinite(np.duration_secs) && np.duration_secs > 0
				? fmtTime(np.duration_secs)
				: "--:--";
		const head = `${song}  ${np.paused ? "⏸" : "▶"} ${fmtTime(np.position_secs)} / ${durText}`;
		const lyricText = np.lyric && np.lyric.length > 0 ? np.lyric : "暂无歌词";
		const lyric = trunc(`♪ ${lyricText}`, cols - 1);
		const pctText = `${percent(np.position_secs, np.duration_secs)}%`;

		const colorTrack = (n: number): string => {
			const { filled, rest } = renderTrack(np.position_secs, np.duration_secs, n);
			return theme.fg("accent", filled) + (rest ? theme.fg("dim", rest) : "");
		};

		// Two-line mode: head + track + pct on line 1, lyric on line 2
		const fixed = strWidth(head) + 2 + TRACK_MIN_TWO_LINE + 1 + strWidth(pctText);
		if (fixed <= cols) {
			const trackN = Math.min(
				TRACK_MAX,
				cols - (strWidth(head) + 2 + 1 + strWidth(pctText)),
			);
			return [`${head}  ${colorTrack(trackN)} ${pctText}`, lyric];
		}
		// Three-line mode
		const trackN = Math.min(TRACK_MAX, cols - (1 + strWidth(pctText)));
		return [
			trunc(head, cols),
			`${colorTrack(Math.max(0, trackN))} ${pctText}`,
			lyric,
		];
	}

	async function tick() {
		const ctx = lastCtx;
		if (!ctx) return;
		const np = enabled ? await readNowPlaying(nowPlayingPath()) : null;
		if (!np) {
			if (lastLinesKey !== "") {
				lastLinesKey = "";
				ctx.ui.setWidget(WIDGET_KEY, undefined);
			}
			return;
		}
		const columns = process.stdout.columns || 80;
		const lines = buildLines(np, columns, ctx.ui.theme);
		const key = lines.join("\n") + `|${placement}`;
		if (key === lastLinesKey) return;
		lastLinesKey = key;
		ctx.ui.setWidget(WIDGET_KEY, lines, { placement });
	}

	function start(ctx: NonNullable<typeof lastCtx>) {
		stop();
		lastCtx = ctx;
		void tick();
		timer = setInterval(() => void tick(), REFRESH_MS);
	}

	function stop() {
		if (timer) clearInterval(timer);
		timer = undefined;
		lastLinesKey = "";
	}

	pi.on("session_start", async (_event, ctx) => {
		start(ctx);
	});

	pi.on("session_shutdown", async () => {
		stop();
		if (lastCtx) lastCtx.ui.setWidget(WIDGET_KEY, undefined);
		lastCtx = undefined;
	});

	pi.registerCommand("mixly-status", {
		description: "Mixly now-playing widget: /mixly-status [on|off|top|bottom]",
		handler: async (args, ctx) => {
			lastCtx = ctx;
			const arg = args.trim().toLowerCase();
			if (arg === "on") enabled = true;
			else if (arg === "off") enabled = false;
			else if (arg === "top") placement = "aboveEditor";
			else if (arg === "bottom") placement = "belowEditor";
			else if (arg !== "") {
				ctx.ui.notify("Usage: /mixly-status [on|off|top|bottom]", "warning");
				return;
			}
			lastLinesKey = ""; // force repaint
			if (enabled) await tick();
			else ctx.ui.setWidget(WIDGET_KEY, undefined);
			ctx.ui.notify(
				`mixly-status: ${enabled ? "on" : "off"}, ${placement === "aboveEditor" ? "above" : "below"} editor (${nowPlayingPath()})`,
				"info",
			);
		},
	});
}

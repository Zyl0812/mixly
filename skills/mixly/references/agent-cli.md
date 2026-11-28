# mixly 机器可读接口（JSON / 控制指令）

Agent 解析输出时一律用 `--json`，不要解析人类可读文本。`--json` 模式下 stdout 只有 JSON，日志和错误在 stderr。

## 歌曲对象

`search` / `parts` / `playlist show` 的歌曲都包含：

```json
{"platform":"qq","id":"0039MnYb0qxYhV","title":"晴天","artists":["周杰伦"],"album":"叶惠美","duration_ms":269000}
```

- `platform` + `id` 原样用于 `mixly play <platform> <id>` 和 `mixly playlist add <歌单> <platform> <id> --name "<title>" --artist "<artists[0]>"`。
- 不要改写 `id`（不加减前缀、不转大小写、不截断）；`local` 的 `id` 是文件路径，带引号传。
- `album`、`duration_ms` 可能为 `null`。

## search --json

```powershell
mixly search "晴天 周杰伦" --platform all --limit 5 --json
```

```json
{"keyword":"晴天 周杰伦","results":[
  {"platform":"local","status":"ok","songs":[]},
  {"platform":"qq","status":"ok","songs":[{"platform":"qq","id":"…","title":"…","artists":["…"],"album":null,"duration_ms":null}]},
  {"platform":"netease","status":"error","songs":[],"error":"…"},
  {"platform":"bilibili","status":"not_logged_in","songs":[],"error":"Bilibili 未登录，请执行 mixly login --platform bilibili"}
]}
```

- `status`：`ok`（成功，`songs` 为空表示确实没搜到）| `not_logged_in`（未发请求）| `error`（网络/风控/接口失败，见 `error`）。
- 退出码：至少一个平台 `ok` 为 0（即使全部为空）；全部失败为 1（stdout 仍有完整 JSON）。
- `results` 顺序即搜索顺序：local 在前，在线平台按优先侧。

## parts --json

```powershell
mixly parts BV1xx411c7mD --json
```

```json
{"bvid":"BV1xx411c7mD","title":"…","author":"…","parts":[
  {"page":1,"part":"开场","platform":"bilibili","id":"BV1xx411c7mD:p1","title":"…（P1·开场）","artists":["…"],"album":null,"duration_ms":180000}
]}
```

每个分 P 的 `id` 一律带 `:pN`，原样 `mixly play bilibili <id>` 只播这一 P。失败时退出码 1，stdout 为空，原因在 stderr。

## playlist show --json

```powershell
mixly playlist show "通勤" --json
```

```json
{"id":"…","name":"通勤","songs":[{"index":0,"platform":"qq","id":"…","title":"…","artists":["…"],"album":null,"duration_ms":null}]}
```

`index` 即 `playlist remove` / `playlist move` 使用的下标。歌单不存在时退出码 1，stdout 为空。

## 播放会话与控制

同一时间只有一个播放会话（`mixly play` / `mixly playlist play` / `mixly tui`）。已有会话时再启动会立即失败（退出码 1，stderr 提示已有会话），不会打断正在播放的那个。

```powershell
mixly control pause  --json    # 暂停；已暂停时再执行 ok=true、changed=false（幂等，可安全重试）
mixly control resume --json    # 继续；同上
mixly control next   --json    # 跳到会话队列的下一首；顺序模式已到末尾时 code=at_end
```

回复是一行 JSON：

```json
{"ok":true,"paused":true,"changed":false,"platform":"qq","song_id":"…","title":"…"}
{"ok":false,"code":"no_session","error":"没有正在运行的 Mixly 播放会话；…"}
```

- 退出码：`ok=true` 为 0，否则为 1。
- `code`：`no_session`（没有会话，先后台 `play`）| `unreachable`（会话进程刚退出或是旧版 mixly）| `not_accepting`（该会话暂不接受控制指令）| `timeout`（正在切歌加载，稍后重试）| `at_end` | `player`（mpv 出错）。
- 换歌单 / 换歌：结束当前播放进程后再启动新的 `play`；不要并行开第二个。

## 播放状态

```powershell
mixly status --json     # 一次性：当前 NowPlaying JSON；无播放时无输出（退出码 0）
mixly status --watch    # 持续：每行一个 NowPlaying JSON 或 null（无播放），内容不变不重复输出
```

NowPlaying v1：

```json
{"version":1,"pid":1234,"updated_at_ms":1700000000000,"platform":"qq","song_id":"…","title":"…","artists":["…"],"position_secs":12.3,"duration_secs":269.0,"paused":false,"lyric":"…","source":"cli"}
```

`source` 为 `cli` 或 `tui`（新增可选字段，旧读取方可忽略）。会话暂停时仍持续刷新 `updated_at_ms`；超过 3 秒未刷新视为无播放。

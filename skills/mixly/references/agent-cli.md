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
- 没找到合适的版本时用 `--page 2` 看下一页，`--limit` 保持不变。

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

## playlist import --json

```powershell
mixly playlist import "https://music.163.com/playlist?id=24381616" --name "通勤" --json
```

```json
{"id":"…","name":"通勤","platform":"netease","count":42}
```

- 支持网易云与 QQ 音乐的歌单、榜单分享链接，也可以传整段分享文案；省略 `--name` 沿用原歌单名。
- 总是新建本地歌单，重名时自动加序号，以返回的 `name` 为准。链接无效、歌单为空或无权查看时退出码 1，stdout 为空。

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

## 歌曲推荐

当用户说“推荐一首歌”“随便放一首”“不知道听什么”等没有指定歌曲的请求时：

1. 阅读当前会话中的最近对话，判断用户可能的：

   - 当前场景或情绪；
   - 喜欢的歌手、歌曲、语言或音乐风格；
   - 明确不喜欢的内容。

2. 执行：

   ```powershell
   mixly playlist list
   ```

   选择最多 3 个与当前需求相关的歌单，再分别执行：

   ```powershell
   mixly playlist show "<歌单名>" --json
   ```

3. 根据最近对话和已有歌单选择一首风格匹配的歌曲。遵守：

   - 不固定推荐《晴天》或命令示例中的歌曲；
   - 优先选择与歌单风格相近、但歌单中尚未出现的歌曲；
   - 不因某位歌手出现次数最多就总是推荐该歌手；
   - 用户没有明确偏好时，根据已有歌单的整体风格合理选择；
   - 最终只选择一首歌，不向用户展示内部候选列表。

4. 使用歌名和歌手搜索并验证：

   ```powershell
   mixly search "<歌曲名> <歌手名>" --platform all --limit 5 --json
   ```

   必须选择歌名和歌手都匹配的正式版本，不选择翻唱、伴奏、DJ 或 Live 版本。默认优先正式音乐平台（QQ/网易云）的版本；**只有用户明确要求 B站 版本时**才从 `--platform bilibili` 的结果中选择。

5. 搜索成功后，用搜索结果中的平台和 ID 在后台精确播放：

   ```powershell
   mixly play <platform> <id>
   ```

   搜索不到时，重新选择一首相似歌曲，不退回固定默认歌曲。

6. 回复用户：

   > 给你推荐并播放了《歌曲名》— 歌手。根据你最近聊到的内容和已有歌单，我觉得这首比较符合你现在的口味。

   根据实际情况调整推荐理由，不编造用户不存在的偏好。

## 出错时

- 播放链接空 / 播放错误 → 让用户 `login`，或换平台/换曲。
- 搜索无结果 / 网络错 → 看 `--json` 里各平台 `status`：`ok` 且为空才是真没搜到；`error` 时试 `--proxy`、缩小关键词；`not_logged_in` 时提示登录。
- 启动播放报“已有 Mixly 播放会话” → 用 `control` 控制它，或结束旧进程后再播。
- B站 未登录 / 登录过期 → 提示用户 `mixly login --platform bilibili` 扫码；不要读取或粘贴 token。
- B站 风控/地区/权限错误 → 尊重结果，不绕过；建议稍后再试。
- mpv 相关失败 → 提示安装 mpv 并加入 PATH。
- 退出码非 0 → 把 stderr 关键信息摘要给用户再决定换策略。

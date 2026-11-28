---
name: mixly
description: >
  Operate the local mixly CLI music player via shell commands: search Netease/QQ/Bilibili
  tracks, recommend one context-aware song from recent conversation and existing
  playlists, import local audio, manage playlists, and play songs or playlists.
  Use when the user asks to play or recommend music, says "推荐一首歌", "随便放一首",
  "不知道听什么", "用 mixly", "放首歌", "建歌单", "导入本地", or runs /mixly.
  Do not use for implementing mixly itself unless the user is coding the player.
allowed-tools:
  - Bash(mixly *)
  - PowerShell(mixly *)
---

# mixly 操作手册

用 shell 命令控制本机 `mixly`（网易云 + QQ + B站 + 本地文件混合歌单播放器，依赖 PATH 上的 mpv）。

## 规则

1. 只用 CLI，不开 `mixly tui`（交互阻塞，不适合 agent）。
2. 找不到 `mixly` 时，Windows 依次尝试 `$env:LOCALAPPDATA\Programs\mixly\mixly.exe`、`~\.cargo\bin\mixly.exe`；仍没有则请用户安装。
3. `play` / `playlist play` 是长驻进程：**后台运行**，要停就 kill；不要前台干等整首歌。暂停/继续/下一首用 `mixly control pause|resume|next`，不要为此 kill 重开。
4. 登录要人扫码：启动 `mixly login --platform netease|qq|bilibili` 后让用户扫终端二维码，不要假装已登录。未登录时 QQ 常拿不到播放链；B站 未登录时搜索会被跳过或提示登录。
5. 需要读结果时用 `--json`（`search` / `parts` / `playlist show`），按 JSON 里的 `platform` + `id` **原样**播放或加歌单，不要从人类可读文本里抠 id，也不要自己改写 id。字段、退出码与错误分类见 [references/agent-cli.md](references/agent-cli.md)。平台参数固定 `netease` | `qq` | `bilibili` | `local`，不要用中文。
6. 同一时间只有一个播放会话：已有会话时新的 `play` 会直接失败（不会打断当前播放）；换歌前先结束旧进程。不要把 token 文件内容贴进对话（含 B站 `bilibili_token.json`）。
7. B站 只播放普通 UGC 视频的音频，无歌词属正常；默认不选 B站 版本，只有用户明确要求时才用。
8. B站多 P 视频：裸 BV/URL 播放默认**全部 P 按顺序连播**；用户只要某一 P 时，先 `mixly parts <id> --json` 列出分 P 标题问选哪 P，再把该 P 的 `id`（`BV...:pN`）原样拿去播（或 URL 加 `?p=N`）。`--all-parts` 只是跳过交互提问，不加也是全部连播。

## 命令速查

```powershell
mixly search "关键词" [--platform all|netease|qq|bilibili|local] [--limit 10] [--json]
mixly play qq 0039MnYb0qxYhV                        # 平台 + id 精确播
mixly play bilibili BV1xx411c7mD                    # B站：BV 号（多 P 视频=全部连播）
mixly play bilibili BV1xx411c7mD:p3                 # 只播第 3 P（parts 输出的 id）
mixly play bilibili https://www.bilibili.com/video/BV1xx/?p=2   # 同上，URL 写法
mixly play bilibili BV1xx411c7mD --all-parts     # 同上，且跳过交互提问
mixly parts BV1xx411c7mD [--json]                 # 列出全部分 P（序号/标题/时长/id）
mixly play "晴天" [--platform qq] [--loop]           # 歌名搜索播（优先完全匹配；同名歌单优先播歌单）
mixly play "通勤" [--playlist] [--random] [--loop]   # 歌单：--playlist 强制按歌单，--random 打乱，--loop 循环
mixly playlist create|list|show|rename|delete ...
mixly playlist show "通勤" --json                    # 带下标与 platform/id 的 JSON
mixly playlist add "通勤" qq <id> --name "晴天" --artist "周杰伦"
mixly playlist add "通勤" bilibili BV1xx411c7mD --name "视频音频"
mixly playlist remove "通勤" 0                       # 下标见 show，从 0 起
mixly playlist move "通勤" 2 0                       # from → to
mixly playlist play "通勤" [--random] [--loop]
mixly control pause|resume|next [--json]             # 控制正在运行的播放会话（pause/resume 幂等）
mixly status --json | --watch                        # 当前播放状态 / 逐行 JSON 持续输出
mixly local import <文件或目录> [--playlist "混合"]
mixly local list | search "关键词" | remove <路径>    # remove 不删磁盘文件
mixly login --platform netease|qq|bilibili
mixly logout --platform bilibili                     # 退出登录并删除本机凭证
mixly config prefer qq|netease|bilibili              # 搜索优先侧持久化（默认 qq）
mixly config show
mixly --prefer netease <子命令>                       # 仅本次覆盖优先侧
mixly --proxy socks5://127.0.0.1:7890 <子命令>        # 需代理时
mixly status --claude                                # Claude Code 状态栏（安装插件后自动刷新）
mixly statusline install                             # 单独安装/修复 Claude Code 状态栏
```

配置与 token 在 `%APPDATA%\mixly\`。

## 常见流程

- **放一首 X**：`search "X" --json` → 从 `status=ok` 的平台选一条，记下 `platform` + `id` → 后台 `play <platform> <id>` → `status --json` 确认后告诉用户在播哪首。
- **暂停 / 继续 / 下一首**：`control pause|resume|next --json`；`code=no_session` 说明没有在播，`at_end` 说明队列已到末尾。
- **建歌单加歌**：`playlist create` → 逐首 `search --json` + `add`（带 `--name`/`--artist` 便于展示）→ `show --json` 确认。
- **整理歌单**：`show --json` 看 `index` → `remove` / `move` / `add` → 再 `show` 复述结果。
- **B站 播放**：先 `mixly login --platform bilibili` 让用户扫码，再 `search --platform bilibili` 或 `play bilibili <BV号/av号/URL>`。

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

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.png">
    <img src="assets/logo.png" alt="mixly logo" width="160">
  </picture>
</p>

<h1 align="center">mixly</h1>

<p align="center">用 Rust 写的轻量 <strong>CLI / TUI</strong> 音乐播放器，可以直接用对话驱动。</p>

<p align="center">
  <img alt="language" src="https://img.shields.io/badge/rust-2021-orange?logo=rust">
  <img alt="license" src="https://img.shields.io/badge/license-MIT-blue">
</p>

<p align="center"><strong>简体中文</strong> | <a href="README.en.md">English</a></p>

## 0.5.0 新版

- **在 TUI 点播，在对话里切歌。** CLI 和 TUI 共享播放状态；另一个终端可以用 `mixly control pause`、`resume` 或 `next` 控制同一个队列。
- **搜索先返回、先选歌。** 各平台独立显示搜索进度；播放页支持真实专辑封面，窄窗口也能打开帮助。
- **Claude Code 音乐状态栏。** 播放时显示歌名和进度，空间充足时附一行歌词。Agent 可通过 `search --json`、`parts --json` 和 `playlist show --json` 读取可直接点播的 ID。

```text
♫ 晚风经过便利店 · 林屿、慢车乐队  ━━━━━━━━━━━━────────────  02:14 / 04:29
╰ 你把零钱数了两遍
```

Mixly 支持网易云、QQ 音乐、Bilibili 和本地音频混合歌单，由 mpv 播放。在线 API 请求和音频流均使用已配置的代理。[TUI 播放界面](assets/screenshots/tui.png)

## 安装（Windows x86_64）

也可以直接对 Claude Code 说「请按 https://github.com/Zyl0812/mixly 的 README 安装 Mixly 0.5.0，并启用音乐状态栏」。

在 PowerShell 5.1 或更高版本运行。升级前先退出正在运行的 Mixly 播放或 TUI 会话。

```powershell
irm https://raw.githubusercontent.com/Zyl0812/mixly/v0.5.0/install.ps1 | iex
mixly --version    # mixly 0.5.0
mixly tui
```

脚本校验发布包的 SHA-256 和程序版本，将 `mixly.exe` 安装到 `%LOCALAPPDATA%\Programs\mixly` 并加入用户 PATH。找不到 mpv 时会尝试 winget 或 Scoop。已打开的其他终端可重新打开后运行 `mixly --version`。

**从本地安装包升级。** 将同一版本的 `install.ps1`、ZIP 和 `.sha256` 放在同一目录，在该目录运行以下命令。本地 ZIP 有配套 `.sha256` 时会先校验，两种安装方式都会核对程序版本。已有歌单、登录信息和主题继续从原配置目录读取。[Windows 发布文件](https://github.com/Zyl0812/mixly/releases/tag/v0.5.0)

```powershell
.\install.ps1 -ArchivePath .\mixly-x86_64-pc-windows-msvc.zip
```

### Claude Code 与其他 Agent

只需要音乐状态栏时，安装 Mixly 后运行 `mixly statusline install`。开始播放后可用 `mixly status --claude` 检查输出。需要通过对话点歌、整理歌单时，再安装 Claude Code 插件。

```powershell
claude plugin marketplace add Zyl0812/mixly --scope user
claude plugin install mixly@mixly --scope user
```

已有公开市场版插件时，用以下命令升级。完成后在 Claude Code 中执行 `/reload-plugins`，或重启会话。

```powershell
claude plugin marketplace update mixly
claude plugin update mixly@mixly --scope user
```

Codex、Grok 和 pi 用户可运行 `mixly skill install codex --global`，把 `codex` 换成对应名称即可。升级内嵌 Skill 时重新运行原安装命令；若提示文件内容不同，先备份个人修改，确认替换后再加 `--force`。pi 的全局安装还会部署状态组件，进入 pi 后运行 `/reload` 即可使用 `/mixly-status`。[Agent skill](#agent-skill)

## 使用

### 登录

先登录再用：QQ 未登录常拿不到播放链接，B站 未登录搜索会被跳过。扫码必须你本人来，AI 只负责把二维码调出来，不会代扫、也不会读你的 token。

**和 Claude Code 说：**

> 帮我登录一下 QQ 音乐

**或者手动敲命令：**

```bash
mixly login --platform qq                    # 一次登录一个平台：netease | qq | bilibili
mixly logout --platform bilibili             # 删除本机凭证
```

### 放歌

**和 Claude Code 说：**

> 放首周杰伦的晴天
>
> 不知道听什么，随便放一首

**或者手动敲命令：**

```bash
mixly search "海阔天空" --platform all        # --page 2 看下一页
mixly play "晴天"                            # 歌名直接播
mixly play qq <song_id>                      # 平台 + id 精确播
mixly play bilibili BV1xx411c7mD             # BV 号 / av 号 / 视频 URL
mixly parts BV1xx411c7mD                     # 多 P 视频：列出每个分 P（序号/标题/时长/id）
mixly play bilibili BV1xx411c7mD:p3          # 只播第 3 P（parts 输出的 id 直接抄）
mixly play bilibili BV1xx411c7mD --all-parts # 多 P 视频：不问直接全部连播
```

多 P 视频（合集、专辑、Live 全场）的默认行为：

- 在终端里直接敲 → 列出全部分 P 并**停下来问你**：回车 / `a` 全部连播，输入序号从该 P 起连播，`q` 取消；
- 在脚本、agent 或任何非交互环境里 → 不问，**全部按顺序连播**；
- 只要某一 P，就用 `BV...:pN` 或 URL 加 `?p=N`，这两种写法都不会触发上面的流程；
- `--all-parts` 只是跳过那句提问，不加也照样是全部连播。

### 配置歌单

**和 Claude Code 说：**

> 建个叫「test」的歌单，把周杰伦这五首加进去
>
> 把test歌单里的第三首删掉，然后随机播

**或者手动敲命令：**

```bash
mixly playlist create "test"
mixly playlist add "test" qq <id> --name "晴天" --artist "周杰伦"
mixly playlist show "test"                   # 看下标，从 0 起
mixly playlist remove "test" 2
mixly playlist move "test" 2 0
mixly playlist play "test" --random --loop
mixly playlist list                          # 另有 rename / delete
mixly playlist import "<分享链接>" --name 通勤   # 导入网易云 / QQ 音乐的歌单或榜单
```

### 导入本地音乐

**和 Claude Code 说：**

> 把我 D 盘那个音乐文件夹导进来

**或者手动敲命令：**

```bash
mixly playlist create "本地"                  # 首次创建，已有同名歌单时跳过
mixly local import D:\Music --playlist "本地"
mixly local list
mixly local remove <路径>                    # 只出库，不删磁盘文件
```

音频旁边有同名 `.lrc`（UTF-8 / UTF-16 / GBK）时会作为歌词显示。

### 搜索优先平台

```bash
mixly config prefer netease                  # 持久化，默认 qq
mixly --prefer qq search "晴天"               # 仅本次覆盖
mixly config show
```

### 播放状态栏

从 `mixly play`、`mixly playlist play` 或 `mixly tui` 开始播放后，当前会话会定期把当前歌曲、进度、暂停状态和歌词写入 `%APPDATA%\mixly\config\now-playing.json`（暂停时也持续刷新），Claude Code 状态栏每秒读一次，不消耗模型 token。

```bash
mixly status --json      # 机器可读状态（无播放时输出空）
mixly status --watch     # 逐行 JSON 持续输出（无播放时为 null），供扩展消费
mixly status --claude    # 渲染 Claude Code status line
mixly statusline install # 单独安装 / 修复状态栏
```

音乐行用 `♫` 表示播放、`‖` 表示暂停。窗口变窄时先收起进度条，再缩短歌手和歌名，优先保留已播时间。窗口至少 44 列、24 行且正在播放时，当前歌词可显示在第二行。未知时长只显示已播时间，`NO_COLOR` 下可用粗细线辨认进度。

已有 `statusLine` 时，安装器会把 `mixly status --claude` 放到原命令前面，播放信息在上、原内容在下。原对象备份到 `~/.claude/mixly-statusline-backup.json`，卸载时精确恢复；配置被改过则默认拒绝覆盖，`--force` 也只移除 Mixly 前缀。

### 控制与 JSON 输出

同一时间只有一个播放会话（CLI `play` 或 `mixly tui`），再启动会直接报错而不打断当前播放；正在播放时用 `control` 控制它：

```bash
mixly control pause            # 暂停（重复执行无副作用）
mixly control resume           # 继续
mixly control next             # 队列下一首
mixly control pause --json     # 一行 JSON 回复：ok / code（no_session、at_end…）/ paused / changed
mixly search "晴天" --json     # 各平台 status=ok|not_logged_in|error + 歌曲 platform/id/title/artists
mixly parts BV1xx411c7mD --json
mixly playlist show "通勤" --json
```

`--json` 时 stdout 只有 JSON，字段与退出码见 [`skills/mixly/references/agent-cli.md`](skills/mixly/references/agent-cli.md)。

### TUI

```bash
mixly tui
```

| 按键 | 操作 |
| --- | --- |
| `j` / `k` | 上下移动 |
| `Tab` / `[` `]` | 切换歌单（分 P 面板打开时改为切换焦点；`⇧Tab` 也可反向） |
| `Enter` | 播放选中项 |
| `Space` | 暂停 / 继续 |
| `Ctrl+↑` / `Ctrl+↓` | 歌单内上移 / 下移选中曲 |
| `n` / `b` | 下一首 / 上一首 |
| `/` | 搜索 |
| `a` | 把选中的搜索结果 / 分 P 加入歌单（弹出歌单选择，Enter 确认；歌单列表里按无效） |
| `p` | B站分 P 面板（打开即持焦点，Enter 播选中 P，`a` 加单 P，`Ctrl+a` 加整个视频，Tab 返回主列表） |
| `o` / `e` | 选中的歌（或分 P）下一首播放 / 加入队尾 |
| `c` / `r` | 新建歌单（粘贴网易云 / QQ 歌单链接则直接导入）/ 重命名 |
| `d` | 删除歌单中选中的歌（搜索态无效） |
| `x` | 删除当前歌单（3 秒内再按一次确认） |
| 右键 | 上下文菜单：歌曲行=播放/删除/调序，歌单标签=删歌单，搜索行=播放/加入歌单 |
| `+` / `-` | 音量 |
| `h` / `l` | 快退 / 快进 5 秒 |
| `m` | 切换播放模式（也可左键点「模式」循环切换，右键点弹出模式菜单） |
| `u` | 播放队列浮层（同视频的分 P 折叠成树） |
| `v` | 列表页 / 播放页 |
| `i` | 查看登录状态（账号 / 凭证有效期，B站实时校验） |
| `t` | 显示 / 隐藏歌词翻译 |
| `s` | 设置：优先平台、响度均衡、歌词翻译（代理与音质为只读状态） |
| `?` / `F1` | 全部快捷键（窄窗口下是单列，`j` / `k` 或滚轮滚动；也可点底栏右端的「? 帮助」） |
| `Esc` | 关分 P 面板 / 退出搜索结果 / 退出 |
| `q` | 退出 |

鼠标：单击选中歌曲、分 P 或歌单标签，双击播放；滚轮滚列表和浮层；进度条可点可拖；音量格可点；右键见上表。

底栏提示跟随当前焦点（歌单 / 搜索结果 / 分 P 面板 / 播放页），窗口再窄也保留「? 帮助」入口。

搜索时三个平台各自返回、先到先显示，标签行右侧能看到每个平台的进度；先到的结果马上就能播放，后到的优先平台结果仍排在前面，已经手动选中的歌不会因此跳走。

支持括号粘贴的终端会给粘贴内容添加边界。Mixly 在搜索框和歌单名输入框中将它作为整段文字接收，多行合成一行，在其他位置忽略整段粘贴。旧控制台若把粘贴作为普通按键发送，请先进入输入框。

光标停在搜索结果最后一条时继续往下，会加载下一页。从搜索结果播放时，那首歌插进现有队列，放完接着放原来的；在歌单里播放则换成整张歌单。

播到后段会提前取好下一首，切歌基本没有空白（B站只提前解析链接，不下载）。TUI 开着时，用命令行或 agent 改了歌单，界面会自动刷新。

退出后再打开 TUI，会恢复上次的队列、播放模式和进度，停在原处，按空格接着放（状态存在配置目录的 `queue.json`）。

播放页会显示当前歌曲的专辑封面（后台下载，走已配置的代理）；没有封面、下载失败或窗口太窄时显示内置 Logo 或只显示文字。

登录和退出登录请在启动 TUI 前通过 `mixly login --platform <平台>` / `mixly logout --platform <平台>` 完成。

## Agent skill

mixly 自带一份 [`skills/mixly/SKILL.md`](skills/mixly/SKILL.md)（附参考文档 `references/agent-cli.md`，一起安装/卸载），已编译进 `mixly.exe`，装进 AI 编码助手后就能用上面那种对话方式操作播放器——背后调的还是同一个 `mixly` 命令，不碰源码。

```powershell
mixly skill install claude --global               # 也可换成 codex / grok / pi；用户目录，所有项目可用
mixly skill install claude --project              # 只装到当前目录
mixly skill path codex --global
mixly skill uninstall codex --global
```

Claude Code 用户走上面[安装](#安装windows-x86_64)里的公开 marketplace 即可（同时装完整 `mixly` skill 和状态栏用的 `play` skill）；`mixly skill install claude --global` 是内嵌插件的本地安装方式。**两者二选一**，不要同时装 `mixly@mixly` 和 `mixly@mixly-local`。

目标文件被改过时安装/卸载会拒绝操作，确认覆盖加 `--force`。装完没识别就重启 Agent。

skill 里写清了规矩，所以 agent 不会瞎搞：

- 只走 CLI，**不开 `mixly tui`**（交互式界面会把 agent 卡死）
- 播放一律**后台运行**，不会前台干等一整首歌；暂停/继续/切歌走 `mixly control`，不会并行开多个 `play`
- 读结果一律用 `--json`，按 `platform` + `id` 原样播放和加歌单
- 登录必须你本人扫码，不会假装已登录，也不会把 token 内容贴进对话
- 常见故障有对应处理：拿不到播放链接 → 提示 `login` 或换平台；搜不到 → 建议 `--proxy` 或换关键词；mpv 报错 → 提示装 mpv

## 配置

配置目录（由 `directories` crate 决定）：

| 系统 | 路径 |
| --- | --- |
| Windows | `%APPDATA%\mixly\config\` |
| Linux | `~/.config/mixly/` |
| macOS | `~/Library/Application Support/mixly/` |

`settings.json` 示例：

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

`quality` 可选 Standard | Higher | Exhigh | Lossless，`preferred_platform` 可选 qq | netease | bilibili。

`player.normalize` 设为 `true` 开启响度均衡，把不同平台、不同专辑的音量拉到相近水平（EBU R128，-16 LUFS）。它会轻微压缩动态范围，默认关闭；TUI 里按 `s` 可随时切换。

`ui`（可整段省略）：`lyric_translation` 控制是否在当前歌词下面显示翻译（平台提供时）；`reduce_motion` 设为 `true` 可关掉歌词换行 / 切歌 / 弹窗过渡、转圈和歌名滚动；`cover` 控制播放页专辑封面，`auto`（默认，kitty / ghostty 用 kitty 图形协议；其它终端启动时会查询一次，确认支持 sixel（如 Windows Terminal 1.22 及以上）就用 sixel 显示原图，否则以及在 tmux / screen 里用彩色字符格）；窗口够宽时封面会自动放大 | `blocks`（强制半块字符格）| `sextant`（强制六分块字符格，细节是半块的 3 倍；需要终端或字体带 Unicode「Symbols for Legacy Computing」字符，Windows Terminal 1.25 及以上自带）| `kitty`（强制 kitty 图形协议）| `sixel`（强制 sixel，终端不支持时封面会显示异常）| `off`（始终显示内置 Logo）。

TUI 主题：`theme` 字段指向配置目录下 `theme/<主题名>.theme.toml`。首次运行会自动写出 `theme/organic.theme.toml` 作为模板，复制改名后即可自定义；文件里只需覆盖想改的颜色（`[colors]` 下 14 个 `#rrggbb` 字段），其余回落到内置 organic 配色。

登录凭证单独存在 `netease_token.json` / `qq_token.json` / `bilibili_token.json`（Bilibili 只保存最小 Cookie 字段）。播放状态快照在 `now-playing.json`，不含任何 token 或 URL。

## Bilibili 说明与限制

- 只播放**普通 UGC 视频的音频**（DASH 音频流）：不请求视频轨、不下载、不转码、不导出。
- 必须用你自己的账号扫码登录；凭证只保存在本机，不写入日志。
- 不支持：番剧/影视 PGC、课程、付费内容、直播；大会员/地区/DRM 限制不绕过；Dolby/Hi-Res 特殊音轨；自动续期（过期后重新扫码）。
- 播放时取账号当前允许的最高普通音频带宽，不做音质档位映射；不整段预取，只按需流式播放（Range）。
- 网页接口属实验性能力，可能随平台变化失效；届时该平台会给出明确错误，不影响网易云/QQ/本地。

## 代理

**和 Claude Code 说：**

> 用 socks5://127.0.0.1:7890 这个代理搜一下海阔天空

**或者手动敲命令：**

```bash
mixly --proxy socks5://127.0.0.1:7890 search "海阔天空"
```

想长期生效就写进 `settings.json` 的 `proxy`（见[配置](#配置)），也可以直接让 Claude Code 帮你改这个文件。

优先级：`--proxy` > `settings.json proxy` > `ALL_PROXY`/`HTTPS_PROXY`/`HTTP_PROXY` > 直连。

音频固定走 mixly 的本地中继（`127.0.0.1:<随机端口>/current`），所以即使 mpv / FFmpeg 本身不支持 SOCKS，SOCKS5 和 HTTPS CDN 也能正常工作。API 客户端与音频中继读取同一套代理设置。

## 许可

MIT（见 [Cargo.toml](Cargo.toml) 中的 `license` 字段）。
